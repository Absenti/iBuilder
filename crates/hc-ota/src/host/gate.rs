//! La passerelle de compatibilité: ce qui doit être vrai **avant** qu'un moteur puisse devenir actif.
//!
//! Deux niveaux, parce que deux moments:
//!
//! * [`check_pack`]: à l'installation, sur le pack **et sur la dylib** (la dylib est l'autorité: chaîne, exports, plateforme sont
//!   relus dans ses octets, le manifeste signé n'est qu'une affirmation qui doit leur être égale);
//! * [`Compat::check_app`]: à chaque activation et à chaque lancement, sur ce que l'emplacement a retenu de l'installation
//!   (une mise à jour de l'app change la chaîne, l'ABI ou la liste de symboles: un moteur installé avant elle peut ne plus convenir
//!   et l'écran dit pourquoi au lieu de le laisser planter l'étape 5).
//!
//! La règle de fond: **la chaîne de shaders de l'hôte est celle que produit l'étape 3 Rust de l'app** (`shader_chain` du
//! `HyperBuild.plist`). Une autre chaîne veut dire des bibliothèques de shaders refusées pour **tous** les jeux: ce n'est pas un
//! changement qu'un pack peut apporter, c'est une mise à jour de l'app.

use std::fmt;

use super::macho::{HostImage, PLATFORM_IOS, PLATFORM_IOS_SIMULATOR};
use super::manifest::HostManifest;

/// `IBUILDER_ABI_VERSION` (`crates/ibuilder-ffi/include/ibuilder.h`): l'app passe la sienne, ceci n'est que le défaut des tests et des outils.
pub const APP_ABI: u32 = 1;
/// `HYPER_ABI_VERSION` (`contracts/hyper_abi.h`).
pub const HYPER_ABI: u32 = 1;

/// Les symboles que l'app résout dans l'hôte chargé: `scripts/build-host.sh` (`REQ_COMMON`, `REQ_ios`) et les `host_symbol(..)` de
/// `crates/ibuilder-pipeline/src/sys/boot.rs`. Le simulateur n'a pas `nvn_live_set` / `nvn_live_ready` (pas de `nvn_mtl.m` là-bas).
pub const REQUIRED_COMMON: &[&str] = &[
    "dm_host_probe_boot",
    "dm_front_set_layer",
    "dm_front_pad_create",
    "dm_front_pad_layout",
    "dm_front_pad_layout_tv",
    "dm_front_tv_attached",
    "dm_game_menu",
    "dm_gamepad_view",
    "dm_glue_start_game",
    "dm_glue_present_game",
    "dm_glue_focus_event",
    "dm_glue_version",
    "dmgame_image_marker",
    "dm_gfx_suspend",
    "dm_audio_suspend",
    "dm_romfs_set_fs_ops",
];
pub const REQUIRED_IOS_ONLY: &[&str] = &["nvn_live_set", "nvn_live_ready"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Ios,
    Simulator,
}

impl Platform {
    pub fn name(self) -> &'static str {
        match self {
            Platform::Ios => "ios",
            Platform::Simulator => "sim",
        }
    }
    pub fn macho(self) -> u32 {
        match self {
            Platform::Ios => PLATFORM_IOS,
            Platform::Simulator => PLATFORM_IOS_SIMULATOR,
        }
    }
    pub fn parse(s: &str) -> Option<Platform> {
        match s {
            "ios" => Some(Platform::Ios),
            "sim" => Some(Platform::Simulator),
            _ => None,
        }
    }
}

/// Ce que l'app en cours exige d'un moteur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppContract {
    /// La chaîne de shaders que produit l'étape 3 de cette app (`shader_chain` du `HyperBuild.plist`).
    pub chain: String,
    pub abi: u32,
    pub hyper_abi: u32,
    /// `CFBundleVersion` en entier (`yyyymmddhhmm`).
    pub build: u64,
    pub platform: Platform,
    /// Symboles que l'app résout dans l'hôte.
    pub required: Vec<String>,
}

impl AppContract {
    /// Le contrat de cette génération de l'app: la liste de symboles de `build-host.sh` pour la plateforme.
    pub fn new(chain: impl Into<String>, build: u64, platform: Platform) -> AppContract {
        let mut required: Vec<String> = REQUIRED_COMMON.iter().map(|s| s.to_string()).collect();
        if platform == Platform::Ios {
            required.extend(REQUIRED_IOS_ONLY.iter().map(|s| s.to_string()));
        }
        AppContract {
            chain: chain.into(),
            abi: APP_ABI,
            hyper_abi: HYPER_ABI,
            build,
            platform,
            required,
        }
    }
}

/// Un refus de la passerelle. `Display` est le texte français que l'écran montre.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// La chaîne de shaders du moteur n'est pas celle de l'app: il faut une mise à jour de l'app.
    ChainMismatch {
        host: String,
        app: String,
    },
    /// Le manifeste dit une chaîne, la dylib en porte une autre (ou aucune).
    ChainDisagrees {
        manifest: String,
        dylib: Option<String>,
    },
    AbiMismatch {
        host: u32,
        app: u32,
    },
    HyperAbiMismatch {
        host: u32,
        app: u32,
    },
    /// L'app résout ces symboles et le moteur ne les exporte pas (ou ne les déclare pas).
    MissingSymbols(Vec<String>),
    /// Le manifeste annonce ces symboles et la dylib ne les exporte pas.
    ClaimedButNotExported(Vec<String>),
    PlatformMismatch {
        host: String,
        app: String,
    },
    /// La plateforme de la dylib (`LC_BUILD_VERSION`) n'est pas celle du manifeste.
    ImagePlatform {
        manifest: String,
        dylib: Option<String>,
    },
    BuildOutOfRange {
        build: u64,
        min: u64,
        max: u64,
    },
}

impl fmt::Display for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Gate::ChainMismatch { host, app } => write!(
                f,
                "chaîne de shaders {host} ≠ {app} (celle de cette app) : ce moteur demande une mise à jour de l'app, pas un moteur seul — toutes les bibliothèques de shaders de tous les jeux seraient refusées"
            ),
            Gate::ChainDisagrees { manifest, dylib } => write!(
                f,
                "le manifeste annonce la chaîne {manifest} mais la dylib porte {} : pack incohérent, refusé",
                dylib.as_deref().unwrap_or("aucune")
            ),
            Gate::AbiMismatch { host, app } => write!(
                f,
                "ABI de l'app {host} requise, cette app est en {app} : ce moteur demande une mise à jour de l'app"
            ),
            Gate::HyperAbiMismatch { host, app } => write!(
                f,
                "contrat hôte (hyper_abi) {host}, cette app parle {app} : ce moteur demande une mise à jour de l'app"
            ),
            Gate::MissingSymbols(s) => write!(
                f,
                "il manque {} symbole{} que l'app résout dans le moteur : {}",
                s.len(),
                if s.len() > 1 { "s" } else { "" },
                list(s)
            ),
            Gate::ClaimedButNotExported(s) => write!(
                f,
                "le manifeste annonce {} symbole{} que la dylib n'exporte pas : {}",
                s.len(),
                if s.len() > 1 { "s" } else { "" },
                list(s)
            ),
            Gate::PlatformMismatch { host, app } => {
                write!(
                    f,
                    "moteur pour la plateforme « {host} », cette app tourne sur « {app} »"
                )
            }
            Gate::ImagePlatform { manifest, dylib } => write!(
                f,
                "le manifeste annonce la plateforme « {manifest} » mais la dylib est « {} » : pack incohérent",
                dylib.as_deref().unwrap_or("inconnue")
            ),
            Gate::BuildOutOfRange { build, min, max } => write!(
                f,
                "cette app est la version {build}, ce moteur est fait pour {}{}",
                if *min > 0 {
                    format!("{min} et après")
                } else {
                    "toute version".to_string()
                },
                if *max > 0 {
                    format!(", jusqu'à {max}")
                } else {
                    String::new()
                }
            ),
        }
    }
}

fn list(s: &[String]) -> String {
    let head: Vec<&str> = s.iter().take(6).map(String::as_str).collect();
    let more = if s.len() > 6 {
        format!(" … (+{})", s.len() - 6)
    } else {
        String::new()
    };
    format!("{}{more}", head.join(", "))
}

/// Ce qu'un emplacement retient du manifeste pour pouvoir se juger plus tard, sans rouvrir la dylib.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub struct Compat {
    pub chain: String,
    pub platform: String,
    pub app_abi: u32,
    pub hyper_abi: u32,
    pub min_build: u64,
    pub max_build: u64,
    /// Les symboles que le moteur déclare fournir (vérifiés exportés à l'installation).
    pub symbols: Vec<String>,
}

impl Compat {
    pub fn from_manifest(m: &HostManifest) -> Compat {
        Compat {
            chain: m.chain.clone(),
            platform: m.platform.clone(),
            app_abi: m.abi.app_abi,
            hyper_abi: m.abi.hyper_abi,
            min_build: m.app.min_build,
            max_build: m.app.max_build,
            symbols: m.abi.symbols.clone(),
        }
    }

    /// Les règles qui ne dépendent que du manifeste. La chaîne d'abord: c'est le refus le plus coûteux à ignorer.
    pub fn check_app(&self, app: &AppContract) -> Result<(), Gate> {
        if self.chain != app.chain {
            return Err(Gate::ChainMismatch {
                host: self.chain.clone(),
                app: app.chain.clone(),
            });
        }
        if self.app_abi != app.abi {
            return Err(Gate::AbiMismatch {
                host: self.app_abi,
                app: app.abi,
            });
        }
        if self.hyper_abi != app.hyper_abi {
            return Err(Gate::HyperAbiMismatch {
                host: self.hyper_abi,
                app: app.hyper_abi,
            });
        }
        if self.platform != app.platform.name() {
            return Err(Gate::PlatformMismatch {
                host: self.platform.clone(),
                app: app.platform.name().into(),
            });
        }
        if app.build < self.min_build || (self.max_build != 0 && app.build > self.max_build) {
            return Err(Gate::BuildOutOfRange {
                build: app.build,
                min: self.min_build,
                max: self.max_build,
            });
        }
        let missing: Vec<String> = app
            .required
            .iter()
            .filter(|r| !self.symbols.contains(r))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(Gate::MissingSymbols(missing));
        }
        Ok(())
    }
}

/// La passerelle complète d'un pack déjà authentifié, **dylib comprise**.
pub fn check_pack(m: &HostManifest, image: &HostImage, app: &AppContract) -> Result<Compat, Gate> {
    // 1. la dylib dit la même chose que le manifeste
    if image.chain.as_deref() != Some(m.chain.as_str()) {
        return Err(Gate::ChainDisagrees {
            manifest: m.chain.clone(),
            dylib: image.chain.clone(),
        });
    }
    if image.platform_name() != Some(m.platform.as_str()) {
        return Err(Gate::ImagePlatform {
            manifest: m.platform.clone(),
            dylib: image.platform_name().map(str::to_string),
        });
    }
    let claimed_missing: Vec<String> = m
        .abi
        .symbols
        .iter()
        .filter(|s| !image.exports.contains(*s))
        .cloned()
        .collect();
    if !claimed_missing.is_empty() {
        return Err(Gate::ClaimedButNotExported(claimed_missing));
    }
    // 2. ce que l'app exige, d'abord sur la dylib elle-même (le refus nomme alors le vrai symbole absent)
    let exported_missing: Vec<String> = app
        .required
        .iter()
        .filter(|r| !image.exports.contains(*r))
        .cloned()
        .collect();
    if !exported_missing.is_empty() && m.chain == app.chain {
        return Err(Gate::MissingSymbols(exported_missing));
    }
    // 3. le reste (chaîne, ABI, plateforme, bornes de build, déclaration des symboles)
    let compat = Compat::from_manifest(m);
    compat.check_app(app)?;
    Ok(compat)
}
