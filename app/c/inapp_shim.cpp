/* The signing engine's adapter: zsign (https://github.com/zhlynn/zsign, MIT), through its own C++ API.
 *
 * This is the only file that knows zsign. It compiles to a real signer only when NXPOCKET_WITH_ZSIGN is defined,
 * which is what tools/build_zsign.sh does once it has built the library; without it the app imports and verifies
 * games and refuses to sign one, rather than leaving behind a framework iOS would reject.
 *
 * Written against zsign's own headers rather than against a wrapper. LiveContainer's ZSign/ directory implements the
 * same API, but that repository is AGPL-3.0, so none of it is used here (see NOTICE).
 */
#include "inapp_shim.h"

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/param.h>
#include <sys/stat.h>
#include <unistd.h>
#include <exception>
#include <set>
#include <string>
#include <vector>

#if defined(NXPOCKET_WITH_ZSIGN)

#include "common/sha.h"
#include "common/fs.h"
#include "macho.h"
#include "openssl.h"

#include <openssl/evp.h>
#include <openssl/pkcs12.h>
#include <openssl/provider.h>
#include <openssl/x509.h>

namespace {

void fail(char *error, int length, const char *message) {
    if (error && length > 0) snprintf(error, static_cast<size_t>(length), "%s", message);
}

bool present(const char *value) { return value && *value; }

constexpr const char *kFreshSuffix = ".nxpocket-fresh";
// zsign's own name for the longer copy of the binary it writes when the signature does not fit (ZMachO::ReallocCodeSignSpace).
constexpr const char *kReallocSuffix = ".archo.0";

// Appends the system's words for a full volume, which are what the chain and the app look for.
std::string noRoomAfter(const char *what, bool noRoom) {
    return noRoom ? std::string(what) + ": " + strerror(ENOSPC) : std::string(what);
}

// Whether the volume of `path` can hold one more copy of it, the signature's few hundredths included.
bool roomForACopy(const std::string &path) {
    struct stat info;
    struct statfs volume;
    if (stat(path.c_str(), &info) != 0 || statfs(path.c_str(), &volume) != 0) return true;
    const uint64_t size = static_cast<uint64_t>(info.st_size);
    return static_cast<uint64_t>(volume.f_bavail) * volume.f_bsize >= size + size / 32 + (1u << 20);
}

// zsign's Sign, which answers yes or no only. When the signature does not fit the binary's slot it writes the whole binary again beside it
// and leaves that copy behind when the write fails: the copy goes, and a full volume is named (the player was otherwise told that the
// certificate is wrong).
bool signBinary(ZMachO &macho, ZSignAsset &asset, const std::string &binary, const char *identifier,
                const std::string &infoSHA1, const std::string &infoSHA256, const std::string &seal, std::string &reason) {
    errno = 0;
    if (macho.Sign(&asset, /* bForce */ true, identifier, infoSHA1, infoSHA256, seal)) return true;
    const int cause = errno;
    const std::string copy = binary + kReallocSuffix;
    struct stat info;
    // looked at before the copy goes, which frees what it took
    const bool noRoom = cause == ENOSPC || (stat(copy.c_str(), &info) == 0 && !roomForACopy(binary));
    unlink(copy.c_str());
    reason = noRoomAfter("zsign could not sign the framework binary", noRoom);
    return false;
}

// Replaces `path` with a byte-identical copy written by write(2), under a new inode.
// zsign signs in place through a MAP_SHARED, PROT_WRITE mapping (ZMachO::OpenFile). When the same process then
// loads the image, iOS treats its cached pages as possibly altered and kills the app in dyld's fixups (SIGKILL
// CODESIGNING, "Invalid Page"), though the file on disk is valid. A fresh file never had a writable mapping.
bool rewriteAsFreshFile(const std::string &path, std::string &reason) {
    struct stat info;
    if (stat(path.c_str(), &info) != 0) {
        reason = "the signed binary is gone: " + std::string(strerror(errno));
        return false;
    }
    int srcFd = open(path.c_str(), O_RDONLY);
    if (srcFd < 0) {
        reason = "the signed binary could not be read back: " + std::string(strerror(errno));
        return false;
    }
    const std::string fresh = path + kFreshSuffix;
    unlink(fresh.c_str());
    int fd = open(fresh.c_str(), O_WRONLY | O_CREAT | O_EXCL, info.st_mode & 07777);
    if (fd < 0) {
        reason = "the fresh copy could not be created: " + std::string(strerror(errno));
        close(srcFd);
        return false;
    }
    // Stream in 1 MiB chunks instead of loading the whole 100-300+ MiB Mach-O into RAM on iOS.
    constexpr size_t kChunk = 1024 * 1024;
    std::vector<uint8_t> buf(kChunk);
    off_t copied = 0;
    while (true) {
        ssize_t r = read(srcFd, buf.data(), buf.size());
        if (r < 0 && errno == EINTR) continue;
        if (r < 0) {
            reason = "the signed binary could not be read back: " + std::string(strerror(errno));
            close(srcFd);
            close(fd);
            unlink(fresh.c_str());
            return false;
        }
        if (r == 0) break;
        size_t off = 0;
        while (off < static_cast<size_t>(r)) {
            ssize_t w = write(fd, buf.data() + off, static_cast<size_t>(r) - off);
            if (w < 0 && errno == EINTR) continue;
            if (w <= 0) {
                reason = "the fresh copy could not be written: " + std::string(strerror(errno));
                close(srcFd);
                close(fd);
                unlink(fresh.c_str());
                return false;
            }
            off += static_cast<size_t>(w);
        }
        copied += r;
    }
    close(srcFd);
    if (copied != info.st_size) {
        reason = "the signed binary could not be read back";
        close(fd);
        unlink(fresh.c_str());
        return false;
    }
    // both always run: a failed fsync must not skip the close (the descriptor would leak)
    const int syncErr = fsync(fd) != 0 ? errno : 0;
    const int closeErr = close(fd) != 0 ? errno : 0;
    if (syncErr != 0 || closeErr != 0) {
        reason = "the fresh copy could not be flushed: " + std::string(strerror(syncErr != 0 ? syncErr : closeErr));
        unlink(fresh.c_str());
        return false;
    }
    if (rename(fresh.c_str(), path.c_str()) != 0) {
        reason = "the fresh copy could not replace the binary: " + std::string(strerror(errno));
        unlink(fresh.c_str());
        return false;
    }
    return true;
}

// A plist <data> element. Named `plistData` (not `data`) to avoid C++17 ADL ambiguity with `std::data(std::string&)`.
std::string plistData(const std::string &base64) { return "<data>" + base64 + "</data>"; }

bool isCancelRequested(nxpocket_cancel_fn isCancelled, void *cancelUser) {
    return isCancelled && isCancelled(cancelUser) != 0;
}

std::string base64Encode(const unsigned char *bytes, int len) {
    std::string out(static_cast<size_t>(4 * ((len + 2) / 3)), '\0');
    int written = EVP_EncodeBlock(reinterpret_cast<unsigned char *>(&out[0]), bytes, len);
    if (written < 0) return std::string();
    out.resize(static_cast<size_t>(written));
    return out;
}

// Streams `path` in 1 MiB chunks computing both SHA-1 and SHA-256 (base64) while polling `isCancelled`
// every chunk, so cancelling an export stops mid-RomFS instead of waiting for multi-GB hashing to finish.
bool hashFileCancellable(const std::string &path, nxpocket_cancel_fn isCancelled, void *cancelUser,
                         std::string &sha1B64, std::string &sha256B64, bool &cancelled) {
    cancelled = false;
    if (isCancelRequested(isCancelled, cancelUser)) {
        cancelled = true;
        return false;
    }
    int fd = open(path.c_str(), O_RDONLY);
    if (fd < 0) return false;

    EVP_MD_CTX *ctx1 = EVP_MD_CTX_new();
    EVP_MD_CTX *ctx256 = EVP_MD_CTX_new();
    bool ok = ctx1 && ctx256
        && EVP_DigestInit_ex(ctx1, EVP_sha1(), NULL) == 1
        && EVP_DigestInit_ex(ctx256, EVP_sha256(), NULL) == 1;

    std::vector<unsigned char> buf(1u << 20);
    while (ok) {
        if (isCancelRequested(isCancelled, cancelUser)) {
            cancelled = true;
            ok = false;
            break;
        }
        ssize_t n = read(fd, buf.data(), buf.size());
        if (n < 0) {
            if (errno == EINTR) continue;
            ok = false;
            break;
        }
        if (n == 0) break;
        if (EVP_DigestUpdate(ctx1, buf.data(), static_cast<size_t>(n)) != 1
            || EVP_DigestUpdate(ctx256, buf.data(), static_cast<size_t>(n)) != 1) {
            ok = false;
            break;
        }
    }

    if (ok) {
        unsigned char d1[EVP_MAX_MD_SIZE];
        unsigned char d256[EVP_MAX_MD_SIZE];
        unsigned int l1 = 0, l256 = 0;
        if (EVP_DigestFinal_ex(ctx1, d1, &l1) == 1 && EVP_DigestFinal_ex(ctx256, d256, &l256) == 1) {
            sha1B64 = base64Encode(d1, static_cast<int>(l1));
            sha256B64 = base64Encode(d256, static_cast<int>(l256));
        } else {
            ok = false;
        }
    }

    if (ctx1) EVP_MD_CTX_free(ctx1);
    if (ctx256) EVP_MD_CTX_free(ctx256);
    close(fd);
    return ok;
}

// A folder without an Info.plist is no bundle: the export stages a loose dylib alone in one, and only the file goes in the IPA. A seal bound
// into its signature would name resources that are not there (codesign: "invalid resource directory"), so such a binary is signed on its own.
bool isBundle(const std::string &framework) {
    struct stat info;
    return stat((framework + "/Info.plist").c_str(), &info) == 0;
}

std::string escape(const std::string &text) {
    std::string out;
    out.reserve(text.size());
    for (char c : text) {
        switch (c) {
            case '&': out += "&amp;"; break;
            case '<': out += "&lt;"; break;
            case '>': out += "&gt;"; break;
            default: out += c;
        }
    }
    return out;
}

// zsign's own rule tables, copied from ZBundle::GenerateCodeResources. A rule value of <true/> means the file must
// be sealed, a weight below 1000 means it may be left out, and 1000 or more means the path is a directory to
// descend into. They have to be written as reals: integers make codesign answer "invalid resource specification
// rule(s)", and flattening the optional/omit flags into bare numbers makes it answer the same.
const char *const kRules =
    "<key>^.*</key><true/>"
    "<key>^.*\\.lproj/</key><dict><key>optional</key><true/><key>weight</key><real>1000</real></dict>"
    "<key>^.*\\.lproj/locversion.plist$</key><dict><key>omit</key><true/><key>weight</key><real>1100</real></dict>"
    "<key>^Base\\.lproj/</key><dict><key>weight</key><real>1010</real></dict>"
    "<key>^version\\.plist$</key><true/>";

const char *const kRules2 =
    "<key>^.*</key><true/>"
    "<key>.*\\.dSYM($|/)</key><dict><key>weight</key><real>11</real></dict>"
    "<key>^(.*/)?\\.DS_Store$</key><dict><key>omit</key><true/><key>weight</key><real>2000</real></dict>"
    "<key>^.*\\.lproj/</key><dict><key>optional</key><true/><key>weight</key><real>1000</real></dict>"
    "<key>^.*\\.lproj/locversion.plist$</key><dict><key>omit</key><true/><key>weight</key><real>1100</real></dict>"
    "<key>^Base\\.lproj/</key><dict><key>weight</key><real>1010</real></dict>"
    "<key>^Info\\.plist$</key><dict><key>omit</key><true/><key>weight</key><real>20</real></dict>"
    "<key>^PkgInfo$</key><dict><key>omit</key><true/><key>weight</key><real>20</real></dict>"
    "<key>^embedded\\.provisionprofile$</key><dict><key>weight</key><real>20</real></dict>"
    "<key>^version\\.plist$</key><dict><key>weight</key><real>20</real></dict>";

bool endsWith(const std::string &text, const std::string &suffix) {
    return text.size() >= suffix.size() && text.compare(text.size() - suffix.size(), suffix.size(), suffix) == 0;
}

// Writes <framework>/_CodeSignature/CodeResources and returns its bytes: the signature's resource slot covers them.
// zsign only generates a seal for an app (GenerateCodeResources is private), yet codesign rejects a bundle with a
// resources slot and no seal on disk. Every file is sealed except the ones a more specific rule omits, the main
// executable (covered by the Mach-O signature) and the seal itself.
bool writeCodeResources(const std::string &framework, const std::string &executableName,
                        nxpocket_cancel_fn isCancelled, void *cancelUser,
                        std::string &seal, std::string &reason, bool &cancelled) {
    cancelled = false;
    if (isCancelRequested(isCancelled, cancelUser)) {
        cancelled = true;
        reason = "signing cancelled";
        return false;
    }
    // Remove any stale temp copy left behind if a previous signing run was killed during rewriteAsFreshFile;
    // otherwise EnumFolder would seal it into CodeResources and rewriteAsFreshFile would unlink it moments later,
    // invalidating the bundle signature.
    const std::string freshName = executableName + kFreshSuffix;
    unlink((framework + "/" + freshName).c_str());
    // the same for zsign's longer copy, left by a run killed while writing it: sealed here, then removed by zsign
    const std::string reallocName = executableName + kReallocSuffix;
    unlink((framework + "/" + reallocName).c_str());

    std::set<std::string> files;
    ZFile::EnumFolder(framework.c_str(), true, NULL, [&](bool isFolder, const std::string &path) {
        if (isCancelRequested(isCancelled, cancelUser)) {
            cancelled = true;
            return true;
        }
        if (!isFolder) files.insert(path.substr(framework.size() + 1));
        return false;
    });
    if (cancelled) {
        reason = "signing cancelled";
        return false;
    }
    files.erase("_CodeSignature/CodeResources");
    files.erase(executableName);
    files.erase(freshName);
    files.erase(reallocName);

    std::string first = "<dict>";
    std::string second = "<dict>";
    for (const std::string &name : files) {
        if (isCancelRequested(isCancelled, cancelUser)) {
            cancelled = true;
            reason = "signing cancelled";
            return false;
        }
        const std::string full = framework + "/" + name;
        const bool nested = name.find(".lproj/") != std::string::npos;
        const bool omitFirst = endsWith(name, ".lproj/locversion.plist");
        const bool omitSecond = omitFirst || endsWith(name, ".DS_Store") || name == "Info.plist" || name == "PkgInfo";
        const std::string key = "<key>" + escape(name) + "</key>";
        struct stat st;
        if (lstat(full.c_str(), &st) == 0 && S_ISLNK(st.st_mode)) {
            char target[PATH_MAX];
            ssize_t len = readlink(full.c_str(), target, sizeof(target) - 1);
            if (len < 0) {
                reason = "a framework symlink could not be read";
                return false;
            }
            target[len] = '\0';
            if (!omitSecond) {
                second += key + "<dict>";
                if (nested) second += "<key>optional</key><true/>";
                second += "<key>symlink</key><string>"
                    + escape(std::string(target, static_cast<size_t>(len)))
                    + "</string></dict>";
            }
            continue;
        }
        std::string sha1, sha256;
        bool fileCancelled = false;
        if (!hashFileCancellable(full, isCancelled, cancelUser, sha1, sha256, fileCancelled)) {
            if (fileCancelled) {
                cancelled = true;
                reason = "signing cancelled";
            } else {
                reason = "a framework file could not be hashed";
            }
            return false;
        }
        if (!omitFirst) {
            if (nested) {
                first += key + "<dict><key>hash</key>" + plistData(sha1) + "<key>optional</key><true/></dict>";
            } else {
                first += key + plistData(sha1);
            }
        }
        if (!omitSecond) {
            second += key + "<dict><key>hash</key>" + plistData(sha1) + "<key>hash2</key>" + plistData(sha256);
            if (nested) second += "<key>optional</key><true/>";
            second += "</dict>";
        }
    }
    first += "</dict>";
    second += "</dict>";

    const std::string plist =
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n"
        "<plist version=\"1.0\"><dict>"
        "<key>files</key>" + first + "<key>files2</key>" + second +
        "<key>rules</key><dict>" + kRules + "</dict>"
        "<key>rules2</key><dict>" + kRules2 + "</dict>"
        "</dict></plist>\n";

    const std::string folder = framework + "/_CodeSignature";
    if (mkdir(folder.c_str(), 0755) != 0) {
        const int cause = errno;
        struct stat status;
        if (stat(folder.c_str(), &status) != 0 || !S_ISDIR(status.st_mode)) {
            reason = noRoomAfter("the _CodeSignature folder could not be created", cause == ENOSPC);
            return false;
        }
    }
    const std::string path = folder + "/CodeResources";
    errno = 0;
    // zsign does not look at what fclose says: a seal cut short by a full volume is only seen by reading it back
    if (!ZFile::WriteFile(path.c_str(), plist) || !ZFile::ReadFile(path.c_str(), seal) || seal != plist) {
        reason = noRoomAfter("the resource seal could not be written", errno == ENOSPC);
        unlink(path.c_str());
        return false;
    }
    return true;
}

// The end of both paths once the asset is ready: seals the framework's files, signs its Mach-O and leaves it as a fresh file.
int signFramework(ZSignAsset &asset, const char *frameworkPath, const char *executableName, const char *identifier,
                  nxpocket_cancel_fn isCancelled, void *cancelUser, char *error, int errorLength) {
    const std::string framework(frameworkPath);
    const std::string binary = framework + "/" + executableName;

    ZMachO macho;
    if (!macho.Init(binary.c_str())) {
        fail(error, errorLength, "the framework binary could not be read as a Mach-O");
        return 1;
    }

    // What zsign's own SignNode does for a bundle: hash the Info.plist on disk into the signature's info slot.
    // Empty strings make zsign fall back to the plist embedded in the Mach-O's __info_plist section.
    std::string infoSHA1;
    std::string infoSHA256;
    std::string infoPlist;
    if (ZFile::ReadFile((framework + "/Info.plist").c_str(), infoPlist) && !infoPlist.empty()) {
        ZSHA::SHA(infoPlist, infoSHA1, infoSHA256);
    }

    std::string seal;
    std::string reason;
    bool cancelled = false;
    if (isBundle(framework) && !writeCodeResources(framework, executableName, isCancelled, cancelUser, seal, reason, cancelled)) {
        fail(error, errorLength, reason.c_str());
        return cancelled ? NXPOCKET_SIGN_CANCELLED : 1;
    }
    if (isCancelRequested(isCancelled, cancelUser)) {
        fail(error, errorLength, "signing cancelled");
        return NXPOCKET_SIGN_CANCELLED;
    }

    // Identifier: the app's own. That is the point of the whole design — the probe found iOS rejects an image
    // carrying a different signature identifier. bForce re-signs a binary that already carries a signature, which
    // is what happens after a certificate renewal.
    if (!signBinary(macho, asset, binary, identifier, infoSHA1, infoSHA256, seal, reason)) {
        fail(error, errorLength, reason.c_str());
        return 1;
    }
    if (isCancelRequested(isCancelled, cancelUser)) {
        fail(error, errorLength, "signing cancelled");
        return NXPOCKET_SIGN_CANCELLED;
    }
    // Sign() ends with CloseFile(), so the writable mapping is gone by now; what is left is its mark on the pages.
    if (!rewriteAsFreshFile(binary, reason)) {
        fail(error, errorLength, reason.c_str());
        return 1;
    }
    return 0;
}

}  // namespace

int nxpocket_zsign_sign_memory_cancellable(const unsigned char *p12, int p12Length, const char *passphrase,
                                           const unsigned char *provision, int provisionLength,
                                           const unsigned char *entitlements, int entitlementsLength,
                                           const char *frameworkPath, const char *executableName, const char *identifier,
                                           nxpocket_cancel_fn isCancelled, void *cancelUser,
                                           char *error, int errorLength) {
    try {
    if (!p12 || p12Length <= 0 || (provisionLength > 0 && !provision)
        || !present(frameworkPath) || !present(executableName) || !present(identifier)) {
        fail(error, errorLength, "the signing request is incomplete");
        return 1;
    }
    if (isCancelRequested(isCancelled, cancelUser)) {
        fail(error, errorLength, "signing cancelled");
        return NXPOCKET_SIGN_CANCELLED;
    }

    // Everything the signer needs is here, in memory. Nothing below writes the .p12 or the password anywhere.
    const std::string p12Data(reinterpret_cast<const char *>(p12), static_cast<size_t>(p12Length));
    const std::string provData = (provision && provisionLength > 0)
        ? std::string(reinterpret_cast<const char *>(provision), static_cast<size_t>(provisionLength))
        : std::string();
    const std::string entitleData = (entitlements && entitlementsLength > 0)
        ? std::string(reinterpret_cast<const char *>(entitlements), static_cast<size_t>(entitlementsLength))
        : std::string();

    ZSignAsset asset;
    // bSHA256Only is ON, and that is not a detail. Left off, zsign writes the SHA-1 CodeDirectory in slot 0 and the
    // SHA-256 one as the alternate, which is the 32-bit layout; codesign computes the SHA-256 hash for a 64-bit
    // image and rejects the result with "code or signature have been modified" (docs/SIGNING.md).
    if (!asset.InitFromMemory(p12Data, passphrase ? passphrase : "", provData, entitleData,
                              /* bSHA256Only */ true)) {
        fail(error, errorLength, "zsign refused the certificate or the provisioning profile");
        return 1;
    }
    // The framework carries what the caller gave, else the profile's own (probe 5C): stock zsign would write an empty dict into a dylib. An explicit empty
    // dict still means "no rights"; with neither a buffer nor a profile there is nothing to write.
    asset.m_bDylibEntitlements = !asset.m_strEntitleData.empty();

    return signFramework(asset, frameworkPath, executableName, identifier, isCancelled, cancelUser, error, errorLength);
    } catch (const std::exception &e) {
        fail(error, errorLength, e.what() && *e.what() ? e.what() : "C++ exception during in-memory signing");
        return 1;
    } catch (...) {
        fail(error, errorLength, "unexpected C++ exception during in-memory signing");
        return 1;
    }
}

int nxpocket_p12_certificate(const unsigned char *p12Bytes, int p12Length, const char *passphrase,
                             unsigned char *der, int derCapacity, int *derLength,
                             char *error, int errorLength) {
    try {
    if (derLength) *derLength = 0;
    if (!p12Bytes || p12Length <= 0 || !der || derCapacity <= 0 || !derLength) {
        fail(error, errorLength, "the .p12 request is incomplete");
        return NXPOCKET_P12_UNREADABLE;
    }
    // The same providers zsign's Init relies on: legacy for the RC2 and 3DES that older exports use, and default,
    // which an explicit load of any provider stops OpenSSL from loading on its own.
    static OSSL_PROVIDER *defaultProvider = OSSL_PROVIDER_load(NULL, "default");
    static OSSL_PROVIDER *legacyProvider = OSSL_PROVIDER_load(NULL, "legacy");
    (void)defaultProvider; (void)legacyProvider;

    const unsigned char *cursor = p12Bytes;
    PKCS12 *p12 = d2i_PKCS12(NULL, &cursor, p12Length);
    if (!p12) {
        fail(error, errorLength, "this file is not a .p12 the signer can decode");
        return NXPOCKET_P12_UNREADABLE;
    }
    const char *password = passphrase ? passphrase : "";
    // The MAC is checked only when there is one, as PKCS12_parse does. SideStore's export carries none: checking it
    // regardless called every password wrong, and it is also what made iOS's SecPKCS12Import answer errSecDecode.
    // An export with no password may have been made with an empty one or with none at all; try both.
    const bool hasMAC = PKCS12_mac_present(p12);
    if (hasMAC && !PKCS12_verify_mac(p12, password, -1) && !(*password == 0 && PKCS12_verify_mac(p12, NULL, 0))) {
        PKCS12_free(p12);
        fail(error, errorLength, "that password does not open this .p12");
        return NXPOCKET_P12_WRONG_PASSWORD;
    }
    EVP_PKEY *key = NULL;
    X509 *certificate = NULL;
    STACK_OF(X509) *chain = NULL;
    int parsed = PKCS12_parse(p12, password, &key, &certificate, &chain);
    PKCS12_free(p12);
    if (!parsed) {
        // Without a MAC nothing tells a wrong password from a damaged file but the decryption failing; the password
        // is by far the likelier of the two.
        if (!hasMAC) {
            fail(error, errorLength, "that password does not open this .p12 (it carries no integrity check, so a "
                                     "damaged file would look the same)");
            return NXPOCKET_P12_WRONG_PASSWORD;
        }
        fail(error, errorLength, "the .p12 opened but its contents could not be decrypted");
        return NXPOCKET_P12_UNREADABLE;
    }
    int status = 0;
    if (!certificate || !key) {
        fail(error, errorLength, "the .p12 holds no certificate with its key");
        status = NXPOCKET_P12_NO_CERTIFICATE;
    } else {
        int length = i2d_X509(certificate, NULL);
        if (length <= 0) {
            fail(error, errorLength, "the certificate could not be encoded");
            status = NXPOCKET_P12_UNREADABLE;
        } else if (length > derCapacity) {
            fail(error, errorLength, "the certificate is larger than expected");
            status = NXPOCKET_P12_TOO_LARGE;
        } else {
            unsigned char *out = der;
            i2d_X509(certificate, &out);
            *derLength = length;
        }
    }
    EVP_PKEY_free(key);
    X509_free(certificate);
    sk_X509_pop_free(chain, X509_free);
    return status;
    } catch (const std::exception &e) {
        fail(error, errorLength, e.what() && *e.what() ? e.what() : "C++ exception while reading .p12");
        return NXPOCKET_P12_UNREADABLE;
    } catch (...) {
        fail(error, errorLength, "unexpected C++ exception while reading .p12");
        return NXPOCKET_P12_UNREADABLE;
    }
}

int nxpocket_sign_adhoc_cancellable(const char *frameworkPath, const char *executableName, const char *identifier,
                                    nxpocket_cancel_fn isCancelled, void *cancelUser,
                                    char *error, int errorLength) {
    try {
    if (!present(frameworkPath) || !present(executableName) || !present(identifier)) {
        fail(error, errorLength, "the ad-hoc signing request is incomplete");
        return 1;
    }
    if (isCancelRequested(isCancelled, cancelUser)) {
        fail(error, errorLength, "signing cancelled");
        return NXPOCKET_SIGN_CANCELLED;
    }

    ZSignAsset asset;
    // Ad-hoc: no certificate and no provisioning profile (ZSignAsset::Init returns as soon as it sees bAdhoc), so
    // the simulator can run the whole signer. bSHA256Only: an arm64 image wants the SHA-256 CodeDirectory in slot
    // 0. m_strSubjectCN stays empty, which makes SlotBuildRequirements emit the empty requirement set.
    if (!asset.Init("", "", "", "", "", /* bAdhoc */ true, /* bSHA256Only */ true, /* bSingleBinary */ false)) {
        fail(error, errorLength, "zsign refused the ad-hoc request");
        return 1;
    }

    return signFramework(asset, frameworkPath, executableName, identifier, isCancelled, cancelUser, error, errorLength);
    } catch (const std::exception &e) {
        fail(error, errorLength, e.what() && *e.what() ? e.what() : "C++ exception during ad-hoc signing");
        return 1;
    } catch (...) {
        fail(error, errorLength, "unexpected C++ exception during ad-hoc signing");
        return 1;
    }
}

#else

/* A build without the signing engine: the app compiles, imports and verifies, and refuses to sign. */
int nxpocket_p12_certificate(const unsigned char *p12, int p12Length, const char *passphrase,
                             unsigned char *der, int derCapacity, int *derLength,
                             char *error, int errorLength) {
    (void)p12; (void)p12Length; (void)passphrase; (void)der; (void)derCapacity;
    if (derLength) *derLength = 0;
    if (error && errorLength > 0) {
        snprintf(error, static_cast<size_t>(errorLength), "this build has no signing engine to read a .p12 with");
    }
    return NXPOCKET_P12_UNREADABLE;
}

int nxpocket_zsign_sign_memory_cancellable(const unsigned char *p12, int p12Length, const char *passphrase,
                                           const unsigned char *provision, int provisionLength,
                                           const unsigned char *entitlements, int entitlementsLength,
                                           const char *frameworkPath, const char *executableName, const char *identifier,
                                           nxpocket_cancel_fn isCancelled, void *cancelUser,
                                           char *error, int errorLength) {
    (void)p12; (void)p12Length; (void)passphrase; (void)provision; (void)provisionLength;
    (void)entitlements; (void)entitlementsLength;
    return nxpocket_sign_adhoc_cancellable(frameworkPath, executableName, identifier, isCancelled, cancelUser, error, errorLength);
}

int nxpocket_sign_adhoc_cancellable(const char *frameworkPath, const char *executableName, const char *identifier,
                                    nxpocket_cancel_fn isCancelled, void *cancelUser,
                                    char *error, int errorLength) {
    (void)frameworkPath; (void)executableName; (void)identifier; (void)isCancelled; (void)cancelUser;
    if (error && errorLength > 0) {
        snprintf(error, static_cast<size_t>(errorLength),
                 "this build has no signing engine: run sign/build_sign_app.sh and rebuild");
    }
    return 1;
}

#endif
