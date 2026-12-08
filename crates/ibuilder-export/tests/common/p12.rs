//! Mac-only stand-in for the app's zsign signer: signs with the identity of a `.p12` through the system's `codesign`.
//! Used by the CLI (`ibuilder-export --p12`) and by the tests, never by the library: the library has no process spawn.
//! The `.p12`'s passphrase is read from the environment, never printed.
#![allow(dead_code)]
use ibuilder_sign::{CodeSigner, Error, SignReport, SignTarget};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct CodesignP12 {
    keychain: PathBuf,
    identity: String,
    entitlements: Option<PathBuf>,
    /// the user keychain search list before the import, put back on drop
    search_list: Vec<String>,
}

/// The user keychain search list (`security list-keychains -d user`), one path per entry.
fn search_list() -> Vec<String> {
    run(Command::new("security").args(["list-keychains", "-d", "user"]))
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().trim_matches('"').to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn set_search_list(list: &[String]) {
    let _ = Command::new("security")
        .args(["list-keychains", "-d", "user", "-s"])
        .args(list)
        .output();
}

fn run(cmd: &mut Command) -> Result<String, String> {
    let o = cmd
        .output()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    if o.status.success() {
        Ok(text)
    } else {
        Err(format!("{:?} failed: {}", cmd.get_program(), text.trim()))
    }
}

impl CodesignP12 {
    /// Imports the `.p12` into a throwaway keychain under `dir`.
    pub fn import(
        dir: &Path,
        p12: &Path,
        passphrase: &str,
        entitlements: Option<PathBuf>,
    ) -> Result<CodesignP12, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let keychain = dir.join(format!("export-test-{}.keychain-db", std::process::id()));
        let _ = std::fs::remove_file(&keychain);
        let kc = keychain.to_string_lossy().into_owned();
        run(Command::new("security").args(["create-keychain", "-p", "pw", &kc]))?;
        run(Command::new("security").args(["set-keychain-settings", &kc]))?;
        run(Command::new("security").args(["unlock-keychain", "-p", "pw", &kc]))?;
        run(Command::new("security").args([
            "import",
            &p12.to_string_lossy(),
            "-k",
            &kc,
            "-P",
            passphrase,
            "-T",
            "/usr/bin/codesign",
        ]))?;
        let _ = run(Command::new("security").args([
            "set-key-partition-list",
            "-S",
            "apple-tool:,apple:,codesign:",
            "-s",
            "-k",
            "pw",
            &kc,
        ]));
        // `codesign --keychain` alone does not find the identity on a fresh CI runner ("no identity found"): the keychain
        // must also be in the user search list. The previous list is put back when the signer is dropped.
        let previous = search_list();
        let mut with_kc = vec![kc.clone()];
        with_kc.extend(previous.iter().filter(|p| **p != kc).cloned());
        set_search_list(&with_kc);
        let listing =
            run(Command::new("security").args(["find-identity", "-p", "codesigning", &kc]))
                .inspect_err(|_| set_search_list(&previous))?;
        let hash = listing
            .lines()
            .find_map(|l| {
                l.split_whitespace()
                    .nth(1)
                    .filter(|h| h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit()))
            })
            .ok_or_else(|| {
                set_search_list(&previous);
                format!("no signing identity in the .p12: {listing}")
            })?
            .to_string();
        Ok(CodesignP12 {
            keychain,
            identity: hash,
            entitlements,
            search_list: previous,
        })
    }
}

impl Drop for CodesignP12 {
    /// The throwaway keychain (and the certificate in it) goes with the signer.
    fn drop(&mut self) {
        set_search_list(&self.search_list);
        let _ = Command::new("security")
            .arg("delete-keychain")
            .arg(&self.keychain)
            .output();
    }
}

impl CodeSigner for CodesignP12 {
    fn mode(&self) -> &str {
        "identity(codesign, .p12 in a throwaway keychain)"
    }
    fn sign(&self, t: &SignTarget<'_>) -> Result<SignReport, Error> {
        let ident = t.identifier.unwrap_or("");
        let mut c = Command::new("codesign");
        c.args([
            "--force",
            "--sign",
            &self.identity,
            "--keychain",
            &self.keychain.to_string_lossy(),
            "--timestamp=none",
        ]);
        if !ident.is_empty() {
            c.args(["--identifier", ident]);
        }
        let is_bundle = t.framework.is_some_and(|dir| {
            dir.extension()
                .is_some_and(|e| e == "app" || e == "framework")
                && dir.join("Info.plist").is_file()
        });
        if let Some(e) = &self.entitlements
            && t.framework
                .is_some_and(|dir| dir.extension().is_some_and(|ext| ext == "app"))
        {
            c.args(["--entitlements", &e.to_string_lossy()]);
        }
        if is_bundle {
            c.arg(t.framework.unwrap());
        } else {
            c.arg(t.executable);
        }
        run(&mut c).map_err(Error::Format)?;
        Ok(SignReport {
            mode: self.mode().into(),
            identifier: ident.into(),
            info: None,
        })
    }
}
