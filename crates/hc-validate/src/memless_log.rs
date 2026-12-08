//! Les lignes `[memless-ab]` que le moteur écrit dans `log.txt` (`engine-patches/0544`,
//! `DM_NVN_MEMLESS_AB=<N>`), et le choix de la passe à comparer.
//!
//! Une passe de capture écrit, à la frame N+4, une ligne par capture puis une ligne `done` :
//!
//! ```text
//! [memless-ab] run=4242-600 frame=600 role=B shot=ab_shot_600.png memless_passes=12 memless_depth_passes=12 memless_stencil_passes=0 depth_scope_passes=14 saved_bytes=8388608 demotions=0 rt_sig=… crop=0,0,1280,720 size=1280x720 format=80 gpu_ms=4.321 gpu_t0_ns=… gpu_t1_ns=… gpu_ts=submission
//! [memless-ab] run=4242-600 frame=601 role=A1 …
//! [memless-ab] run=4242-600 frame=602 role=A2 …
//! [memless-ab] run=4242-600 frame=603 role=A3 …
//! [memless-ab] run=4242-600 done frames=600..603 B=600 A1=601 A2=602 A3=603 shots=4 rt_sig_same=yes twins_premade=1 twins_late=0 dir=…
//! ```
//!
//! `memless_depth_passes`, `memless_stencil_passes`, `depth_scope_passes` et, sur la ligne `done`,
//! `twins_premade` / `twins_late` viennent de `engine-patches/0547` : un journal d'avant 0547 ne les
//! a pas, ils sont alors `None` (rétrocompatible : la porte P1 n'exige la profondeur que quand le
//! journal dit que la cible en a).
//!
//! `log.txt` est ouvert en ajout : plusieurs passes s'y suivent. [`last_complete_run`] prend la
//! **dernière** passe dont les quatre lignes et la ligne `done` sont là — celle dont les PNG du
//! dossier sont les captures (ils sont réécrits sous les mêmes noms à chaque passe). Une ligne d'une
//! capture manquée porte `shot=none missing=<raison>` : la passe est alors incomplète, et refusée.

use core::fmt;
use std::collections::BTreeMap;

/// Une ligne de capture.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub run: String,
    pub frame: u64,
    /// `B`, `A1`, `A2` ou `A3`.
    pub role: String,
    /// Le nom du PNG dans le dossier de la capture.
    pub shot: String,
    pub memless_passes: u64,
    /// `memless_depth_passes` (0547) : `None` dans un journal d'avant 0547.
    pub memless_depth_passes: Option<u64>,
    /// `memless_stencil_passes` (0547).
    pub memless_stencil_passes: Option<u64>,
    /// `depth_scope_passes` (0547) : les passes de la frame qui attachaient une cible de profondeur
    /// dans le périmètre de 0543, promue ou non.
    pub depth_scope_passes: Option<u64>,
    pub saved_bytes: u64,
    pub demotions: u64,
    pub rt_sig: String,
    pub crop: String,
    pub size: (u32, u32),
    /// `None` quand le moteur n'avait pas le temps GPU de la frame (`na`).
    pub gpu_ms: Option<f64>,
    pub gpu_ts: String,
}

/// Une passe complète : B, A1, A2, A3 et sa ligne `done`.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub id: String,
    pub b: Shot,
    pub a1: Shot,
    pub a2: Shot,
    pub a3: Shot,
    /// `rt_sig_same=yes` de la ligne `done` (les quatre frames ont dessiné les mêmes passes).
    pub rt_sig_same: bool,
    /// `twins_premade` de la ligne `done` (0547) : jumeaux privés faits avant B, déjà dans l'ensemble
    /// de résidence.
    pub twins_premade: Option<u64>,
    /// `twins_late` (0547) : jumeaux faits à A1 faute d'avoir pu l'être avant B.
    pub twins_late: Option<u64>,
}

/// Pourquoi aucune passe n'a été retenue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogError {
    /// Aucune ligne `[memless-ab]` : le moteur ne lisait pas `DM_NVN_MEMLESS_AB`, ou la passe n'a
    /// pas atteint la frame N+4.
    NoLines,
    /// Des lignes, mais aucune passe complète (une capture manquée, ou la ligne `done` absente).
    Incomplete { run: String, why: String },
    /// Une ligne illisible (champ absent ou non numérique).
    BadLine { line: String, field: &'static str },
}

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoLines => write!(
                f,
                "aucune ligne [memless-ab] : DM_NVN_MEMLESS_AB n'a pas tourné jusqu'à la frame N+4"
            ),
            Self::Incomplete { run, why } => write!(f, "passe {run} incomplète : {why}"),
            Self::BadLine { line, field } => {
                write!(f, "champ `{field}` absent ou illisible dans : {line}")
            }
        }
    }
}

impl std::error::Error for LogError {}

fn fields(line: &str) -> BTreeMap<&str, &str> {
    let start = line
        .find("[memless-ab]")
        .map(|i| i + "[memless-ab]".len())
        .unwrap_or(0);
    line[start..]
        .split_ascii_whitespace()
        .filter_map(|w| w.split_once('='))
        .collect()
}

fn num(m: &BTreeMap<&str, &str>, line: &str, k: &'static str) -> Result<u64, LogError> {
    m.get(k)
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| LogError::BadLine {
            line: line.to_string(),
            field: k,
        })
}

/// Un champ qui peut manquer (journal d'avant 0547) mais pas être illisible.
fn opt_num(m: &BTreeMap<&str, &str>, line: &str, k: &'static str) -> Result<Option<u64>, LogError> {
    match m.get(k) {
        None => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| LogError::BadLine {
            line: line.to_string(),
            field: k,
        }),
    }
}

fn shot(line: &str) -> Result<Shot, LogError> {
    let m = fields(line);
    let s = |k: &'static str| {
        m.get(k)
            .map(|v| v.to_string())
            .ok_or_else(|| LogError::BadLine {
                line: line.to_string(),
                field: k,
            })
    };
    let size = m
        .get("size")
        .and_then(|v| v.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .ok_or_else(|| LogError::BadLine {
            line: line.to_string(),
            field: "size",
        })?;
    Ok(Shot {
        run: s("run")?,
        frame: num(&m, line, "frame")?,
        role: s("role")?,
        shot: s("shot")?,
        memless_passes: num(&m, line, "memless_passes")?,
        memless_depth_passes: opt_num(&m, line, "memless_depth_passes")?,
        memless_stencil_passes: opt_num(&m, line, "memless_stencil_passes")?,
        depth_scope_passes: opt_num(&m, line, "depth_scope_passes")?,
        saved_bytes: num(&m, line, "saved_bytes")?,
        demotions: num(&m, line, "demotions")?,
        rt_sig: s("rt_sig")?,
        crop: s("crop")?,
        size,
        gpu_ms: m.get("gpu_ms").and_then(|v| v.parse().ok()),
        gpu_ts: m.get("gpu_ts").map(|v| v.to_string()).unwrap_or_default(),
    })
}

/// La dernière passe complète de `text` (le contenu de `log.txt`, ou d'un journal qui contient ses
/// lignes au milieu d'autres : seules les lignes `[memless-ab]` comptent).
pub fn last_complete_run(text: &str) -> Result<Run, LogError> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("[memless-ab]"))
        .collect();
    if lines.is_empty() {
        return Err(LogError::NoLines);
    }
    let mut last_err: Option<LogError> = None;
    // de la fin : une ligne `done`, puis ses quatre captures (même run) avant elle
    for (i, l) in lines.iter().enumerate().rev() {
        let m = fields(l);
        if !l.contains(" done ") {
            continue;
        }
        let Some(&id) = m.get("run") else { continue };
        let mut byrole: BTreeMap<String, Shot> = BTreeMap::new();
        let mut why: Option<String> = None;
        for p in lines[..i].iter().rev() {
            if fields(p).get("run") != Some(&id) || p.contains(" done ") || p.contains(" begin ") {
                continue;
            }
            let s = shot(p)?;
            if s.shot == "none" && why.is_none() {
                why = Some(format!(
                    "capture {} manquée ({})",
                    s.role,
                    fields(p).get("missing").copied().unwrap_or("?")
                ));
            }
            byrole.entry(s.role.clone()).or_insert(s);
            if byrole.len() == 4 {
                break;
            }
        }
        let take = |r: &str| byrole.get(r).cloned();
        match (take("B"), take("A1"), take("A2"), take("A3"), why) {
            (Some(b), Some(a1), Some(a2), Some(a3), None) => {
                return Ok(Run {
                    id: id.to_string(),
                    b,
                    a1,
                    a2,
                    a3,
                    rt_sig_same: m.get("rt_sig_same") == Some(&"yes"),
                    twins_premade: opt_num(&m, l, "twins_premade")?,
                    twins_late: opt_num(&m, l, "twins_late")?,
                });
            }
            (.., Some(w)) => {
                last_err = Some(LogError::Incomplete {
                    run: id.to_string(),
                    why: w,
                })
            }
            _ => {
                last_err = Some(LogError::Incomplete {
                    run: id.to_string(),
                    why: format!("{} ligne(s) de capture sur 4", byrole.len()),
                })
            }
        }
        break; // the last `done` decides: an older run's PNG files were overwritten by this one's
    }
    Err(last_err.unwrap_or_else(|| LogError::Incomplete {
        run: fields(lines[lines.len() - 1])
            .get("run")
            .copied()
            .unwrap_or("?")
            .to_string(),
        why: "pas de ligne done (la passe n'a pas atteint la frame N+4)".to_string(),
    }))
}
