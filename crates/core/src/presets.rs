//! Presets and Character anchors (DESIGN §9, D9–D11).
//!
//! A preset is a sparse set of knob values over Balanced (= the schema defaults).
//! `CharacterAnchors::at(t)` maps the future Faithful ↔ Wow slider position to a full
//! parameter set: continuous knobs interpolate piecewise through the anchors at t = 0, ½, 1;
//! enums and bools step at thresholds.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::params::{Interp, Kind, ParamSchema, ParamValues, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineKind {
    #[default]
    Parametric,
    ClassicMatrix,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub engine: EngineKind,
    /// Position on the Faithful ↔ Wow axis, for anchors.
    #[serde(default)]
    pub character: Option<f32>,
    #[serde(default)]
    pub values: ParamValues,
    /// Shipped with Atmosify (vs. saved by the user).
    #[serde(skip)]
    pub builtin: bool,
}

impl Preset {
    /// Full parameter set: schema defaults (Balanced) overridden by this preset.
    pub fn resolve(&self) -> ParamValues {
        self.values.over(&ParamSchema::get().defaults())
    }
}

#[derive(Clone, Debug)]
pub struct CharacterAnchors {
    pub faithful: ParamValues,
    pub balanced: ParamValues,
    pub wow: ParamValues,
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

impl CharacterAnchors {
    pub fn at(&self, t: f32) -> ParamValues {
        let t = t.clamp(0.0, 1.0);
        let mut out = ParamValues::default();
        for d in &ParamSchema::get().params {
            let (f, b, w) = (
                self.faithful.get(d.id).unwrap_or(&d.default),
                self.balanced.get(d.id).unwrap_or(&d.default),
                self.wow.get(d.id).unwrap_or(&d.default),
            );
            let v = match (&d.kind, d.interp) {
                (Kind::Num { .. }, interp @ (Interp::Linear | Interp::Eased)) => {
                    let (a, z, u) = if t <= 0.5 { (f, b, t * 2.0) } else { (b, w, t * 2.0 - 1.0) };
                    let u = if interp == Interp::Eased { smooth(u) } else { u };
                    match (a.as_f32(), z.as_f32()) {
                        // Exact at the anchors, so a preset round-trips bit-identically.
                        (Some(_), Some(z)) if u >= 1.0 => Value::Num(z),
                        (Some(a), Some(z)) => Value::Num(a + (z - a) * u),
                        _ => b.clone(),
                    }
                }
                (_, Interp::Step { lo, hi }) => {
                    if t < lo {
                        f.clone()
                    } else if t < hi {
                        b.clone()
                    } else {
                        w.clone()
                    }
                }
                _ => b.clone(),
            };
            out.set(d.id, v);
        }
        out
    }

    /// Nearest anchor position if `values` equals one of the anchors exactly.
    pub fn which(&self, values: &ParamValues) -> Option<f32> {
        let full = |a: &ParamValues| a.over(&ParamSchema::get().defaults());
        if full(&self.faithful) == *values {
            Some(0.0)
        } else if full(&self.balanced) == *values {
            Some(0.5)
        } else if full(&self.wow) == *values {
            Some(1.0)
        } else {
            None
        }
    }
}

#[derive(Deserialize)]
struct CatalogFile {
    #[serde(default)]
    preset: Vec<Preset>,
}

pub const ANCHORS_TOML: &str = include_str!("../../../presets/anchors.toml");
pub const CATALOG_TOML: &str = include_str!("../../../presets/catalog.toml");

#[derive(Clone, Debug)]
pub struct PresetLibrary {
    pub presets: Vec<Preset>,
    pub anchors: CharacterAnchors,
}

impl PresetLibrary {
    /// The built-in anchors and catalog (embedded from `presets/*.toml`).
    pub fn builtin() -> PresetLibrary {
        let anchors: BTreeMap<String, Preset> = toml::from_str(ANCHORS_TOML).expect("anchors.toml parses");
        let get = |id: &str| -> Preset {
            let mut p = anchors.get(id).unwrap_or_else(|| panic!("anchor {id} missing")).clone();
            p.id = id.into();
            p.builtin = true;
            let w = p.values.sanitize();
            assert!(w.is_empty(), "anchor {id}: {w:?}");
            p
        };
        let (f, b, w) = (get("max-faithful"), get("balanced"), get("max-wow"));
        let catalog: CatalogFile = toml::from_str(CATALOG_TOML).expect("catalog.toml parses");
        let mut presets = vec![f.clone(), b.clone(), w.clone()];
        for mut p in catalog.preset {
            p.builtin = true;
            let warn = p.values.sanitize();
            assert!(warn.is_empty(), "preset {}: {warn:?}", p.id);
            presets.push(p);
        }
        PresetLibrary {
            presets,
            anchors: CharacterAnchors { faithful: f.resolve(), balanced: b.resolve(), wow: w.resolve() },
        }
    }

    /// Add user presets from `dir/*.toml` (one preset per file). Returns per-file warnings.
    pub fn load_user_dir(&mut self, dir: &Path) -> Vec<String> {
        let mut warn = vec![];
        let Ok(rd) = std::fs::read_dir(dir) else { return warn };
        let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml")).collect();
        paths.sort();
        for path in paths {
            match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| toml::from_str::<Preset>(&s).map_err(|e| e.to_string())) {
                Ok(mut p) => {
                    if p.id.is_empty() {
                        p.id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    }
                    for w in p.values.sanitize() {
                        warn.push(format!("{}: {w}", path.display()));
                    }
                    self.presets.retain(|q| q.id != p.id || q.builtin);
                    if self.presets.iter().any(|q| q.id == p.id) {
                        p.id = format!("user-{}", p.id);
                    }
                    self.presets.push(p);
                }
                Err(e) => warn.push(format!("{}: {e}", path.display())),
            }
        }
        warn
    }

    pub fn get(&self, id: &str) -> Option<&Preset> {
        self.presets.iter().find(|p| p.id.eq_ignore_ascii_case(id) || p.name.eq_ignore_ascii_case(id))
    }

    pub fn balanced(&self) -> &Preset {
        self.get("balanced").expect("balanced preset")
    }

    /// Serialize a user preset to TOML.
    pub fn to_toml(p: &Preset) -> String {
        toml::to_string_pretty(p).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_library_loads() {
        let lib = PresetLibrary::builtin();
        assert!(lib.get("max-wow").is_some());
        assert!(lib.get("Classic Matrix").is_some());
        assert_eq!(lib.get("classic-matrix").unwrap().engine, EngineKind::ClassicMatrix);
        assert_eq!(lib.balanced().resolve(), ParamSchema::get().defaults());
    }

    #[test]
    fn anchors_interpolate() {
        let lib = PresetLibrary::builtin();
        let a = &lib.anchors;
        assert_eq!(a.at(0.0), a.faithful);
        assert_eq!(a.at(0.5), a.balanced);
        assert_eq!(a.at(1.0), a.wow);
        let q = a.at(0.75);
        let imm = q.f("immersion");
        assert!(imm > 0.5 && imm < 1.0, "{imm}");
        assert_eq!(q.choice("center"), "Focused"); // step at 0.75 → wow
        assert_eq!(a.which(&a.at(0.0)), Some(0.0));
    }
}
