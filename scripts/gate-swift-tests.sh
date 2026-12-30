#!/usr/bin/env bash
# gate-swift-tests.sh [<root>] -- compile and run fast native Swift unit tests for HyperCore logic: the real production sources (the list is in the swiftc call
# below), directly on macOS with lightweight C/Settings mocks.
#
# Exit status: 0 all checks pass, 1 compile/test failure, 2 bad argument or missing tool.
set -uo pipefail

SCRIPT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ "${1:-}" != "" ] && [[ "${1:-}" != -* ]]; then
  ROOT="$1"
  shift
else
  ROOT="$SCRIPT_ROOT"
fi
[ -d "$ROOT" ] || { echo "gate-swift-tests.sh: not a directory: $ROOT" >&2; exit 2; }
command -v swiftc >/dev/null 2>&1 || { echo "gate-swift-tests.sh: swiftc is missing" >&2; exit 2; }
command -v openssl >/dev/null 2>&1 || { echo "gate-swift-tests.sh: openssl is missing" >&2; exit 2; }

TMPDIR_SWIFT="$(mktemp -d "${TMPDIR:-/tmp}/gate-swift-tests.XXXXXX")" || exit 2
trap 'rm -rf "$TMPDIR_SWIFT"' EXIT

# Generate an ephemeral self-signed PKCS#12 fixture (passphrase contains '&', '=', '#').
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout "$TMPDIR_SWIFT/key.pem" \
  -out "$TMPDIR_SWIFT/cert.pem" \
  -days 1 -subj "/CN=HyperCoreTest" >/dev/null 2>&1 || {
    echo "FAIL swift-tests: openssl req failed" >&2
    exit 1
  }
openssl pkcs12 -export \
  -inkey "$TMPDIR_SWIFT/key.pem" \
  -in "$TMPDIR_SWIFT/cert.pem" \
  -out "$TMPDIR_SWIFT/test.p12" \
  -passout "pass:p&w=1#ok" >/dev/null 2>&1 || {
    echo "FAIL swift-tests: openssl pkcs12 failed" >&2
    exit 1
  }
openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout "$TMPDIR_SWIFT/ou-key.pem" \
  -out "$TMPDIR_SWIFT/ou-cert.pem" \
  -days 30 -subj "/CN=Apple Development: Test/OU=OU98765432" >/dev/null 2>&1 || {
    echo "FAIL swift-tests: openssl req (OU) failed" >&2
    exit 1
  }
openssl pkcs12 -export \
  -inkey "$TMPDIR_SWIFT/ou-key.pem" \
  -in "$TMPDIR_SWIFT/ou-cert.pem" \
  -out "$TMPDIR_SWIFT/test-ou.p12" \
  -passout "pass:testpass" >/dev/null 2>&1 || {
    echo "FAIL swift-tests: openssl pkcs12 (OU) failed" >&2
    exit 1
  }

BIN="$TMPDIR_SWIFT/hypercore-logic-tests"
swiftc -O -parse-as-library \
  -o "$BIN" \
  "$ROOT/ios-app/HyperCore/System/SigningInspector.swift" \
  "$ROOT/ios-app/HyperCore/Library/TouchLayoutLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/SideStoreCertImport.swift" \
  "$ROOT/ios-app/HyperCore/Engine/AmiiboBridge.swift" \
  "$ROOT/ios-app/HyperCore/Engine/DynamicScaleGovernor.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ShaderPrepPolicy.swift" \
  "$ROOT/ios-app/HyperCore/Engine/PipelinePrebuildLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/UnrealGameDetector.swift" \
  "$ROOT/ios-app/HyperCore/Engine/SeedListsLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/FormatReadersLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/SeedListStore.swift" \
  "$ROOT/ios-app/HyperCore/Settings/LicensesLogic.swift" \
  "$ROOT/ios-app/HyperCore/App/WelcomeLogic.swift" \
  "$ROOT/ios-app/HyperCore/Build/CounterPlaceLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/GameGfxFeatureDetector.swift" \
  "$ROOT/ios-app/HyperCore/Engine/SessionTelemetry.swift" \
  "$ROOT/ios-app/HyperCore/Engine/SessionHistory.swift" \
  "$ROOT/ios-app/HyperCore/Engine/HostCapabilities.swift" \
  "$ROOT/ios-app/HyperCore/System/DecisionJournalLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/DiskRoomLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/CompatCardLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/PerfImpactEstimator.swift" \
  "$ROOT/ios-app/HyperCore/Engine/CustomProfiles.swift" \
  "$ROOT/ios-app/HyperCore/Engine/GameTitleFormatter.swift" \
  "$ROOT/ios-app/HyperCore/Engine/DownloadMetrics.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ProgressEta.swift" \
  "$ROOT/ios-app/HyperCore/Engine/GameLifecycleLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/LaunchChoicesLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/HeatGearLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/SyncAndBatchLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ContrastMath.swift" \
  "$ROOT/ios-app/HyperCore/System/SaveArchiveNaming.swift" \
  "$ROOT/ios-app/HyperCore/System/SaveVault.swift" \
  "$ROOT/ios-app/HyperCore/System/FlagDoctorLogic.swift" \
  "$ROOT/ios-app/HyperCore/Settings/SettingsSearchLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/TempSweepLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/StorageLeftoverLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/DLCImportStaging.swift" \
  "$ROOT/ios-app/HyperCore/Library/DLCListLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/UpdateSelectionLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/BuiltStateLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/EngineRebuildBannerLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/LanguageChoiceLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/ControllerMapLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/ExportCompanionLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/LogRedactor.swift" \
  "$ROOT/ios-app/HyperCore/System/SaveProfilesLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/GameGuideLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/SaveSyncLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ModsReportLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/PackageMetaLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/MemoryFitLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ShaderBridgeLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/CompanionChoiceLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/PlayConfigLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/ShaderPackSyncLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/OverlayControllerLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/RelaunchGuardLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/ShaderDeltaSyncLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/AccessibilityLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/AirReportLogic.swift" \
  "$ROOT/ios-app/HyperCore/Engine/BackgroundTaskIDs.swift" \
  "$ROOT/ios-app/HyperCore/Engine/ProgramSwitch.swift" \
  "$ROOT/ios-app/HyperCore/Settings/SFTPSetupLogic.swift" \
  "$ROOT/ios-app/HyperCore/Build/StageTextLogic.swift" \
  "$ROOT/ios-app/HyperCore/Build/BuildScreenLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/CrashDoctorLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/BuildSlotsLogic.swift" \
  "$ROOT/ios-app/HyperCore/System/ExportInstallLogic.swift" \
  "$ROOT/ios-app/HyperCore/Library/ExplicitRowsLogic.swift" \
  "$ROOT/ios-app/Tests/FeatureLogicTests.swift" \
  "$ROOT/ios-app/Tests/SeedListTests.swift" \
  "$ROOT/ios-app/Tests/WelcomeCounterTests.swift" \
  "$ROOT/ios-app/Tests/HyperCoreLogicTests.swift" || {
    echo "FAIL swift-tests: swiftc compilation failed" >&2
    exit 1
  }

TEST_P12_PATH="$TMPDIR_SWIFT/test.p12" \
TEST_P12_OU_PATH="$TMPDIR_SWIFT/test-ou.p12" \
"$BIN" "$@"
