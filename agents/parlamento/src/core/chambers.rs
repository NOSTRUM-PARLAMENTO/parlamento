use serde::{Deserialize, Serialize};

use crate::baml_client::types::{
    Chamber as BamlChamber, Committee as BamlCommittee, Track as BamlTrack,
};
use crate::workspace::catalog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Chamber {
    LowerHouse,
    Senate,
    Budget,
    President,
    Guard,
}

impl Chamber {
    pub const ALL: [Chamber; 5] = [
        Self::LowerHouse,
        Self::Senate,
        Self::Budget,
        Self::President,
        Self::Guard,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "lower_house" | "lower-house" | "camara_baja" => Self::LowerHouse,
            "senate" | "senado" => Self::Senate,
            "budget" | "presupuesto" => Self::Budget,
            "president" | "presidencia" => Self::President,
            "guard" | "guardia" => Self::Guard,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::LowerHouse => "lower_house",
            Self::Senate => "senate",
            Self::Budget => "budget",
            Self::President => "president",
            Self::Guard => "guard",
        }
    }

    pub fn to_baml(self) -> BamlChamber {
        match self {
            Self::LowerHouse => BamlChamber::LOWER_HOUSE,
            Self::Senate => BamlChamber::SENATE,
            Self::Budget => BamlChamber::BUDGET,
            Self::President => BamlChamber::PRESIDENT,
            Self::Guard => BamlChamber::GUARD,
        }
    }
}

impl Serialize for Chamber {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Track {
    FastTrack,
    Committee,
    Urgent,
    PlenaryColosseum,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ColosseumSpec {
    pub default_format: &'static str,
    pub attack_max_words: usize,
    pub proposal_max_words: usize,
    pub reply_max_words: usize,
}

impl Track {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "fast_track" | "fast-track" | "consent" => Self::FastTrack,
            "committee" | "comision" => Self::Committee,
            "urgent" | "urgente" => Self::Urgent,
            "plenary_colosseum" | "plenary" | "colosseum" | "pleno" => Self::PlenaryColosseum,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FastTrack => "fast_track",
            Self::Committee => "committee",
            Self::Urgent => "urgent",
            Self::PlenaryColosseum => "plenary_colosseum",
        }
    }

    pub fn to_baml(self) -> BamlTrack {
        match self {
            Self::FastTrack => BamlTrack::FAST_TRACK,
            Self::Committee => BamlTrack::COMMITTEE,
            Self::Urgent => BamlTrack::URGENT,
            Self::PlenaryColosseum => BamlTrack::PLENARY_COLOSSEUM,
        }
    }

    /// Guillotine round budget per legislative track.
    pub fn max_debate_rounds(self) -> usize {
        match self {
            Self::FastTrack => 0,
            Self::Committee | Self::Urgent => 1,
            Self::PlenaryColosseum => 2,
        }
    }

    pub fn activates_colosseum(self) -> bool {
        self == Self::PlenaryColosseum
    }

    /// Aligned with plugins/dakuar-skills/skills/logic-colosseum/SKILL.md word limits.
    pub fn colosseum_spec(self) -> Option<ColosseumSpec> {
        if self.activates_colosseum() {
            Some(ColosseumSpec {
                default_format: "red-team",
                attack_max_words: 60,
                proposal_max_words: 900,
                reply_max_words: 400,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Committee {
    None,
    Tech,
    Strategy,
    Ui,
    Writing,
}

impl Committee {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "none" | "" => Self::None,
            "tech" | "tecnica" => Self::Tech,
            "strategy" | "estrategia" => Self::Strategy,
            "ui" | "design" => Self::Ui,
            "writing" | "redaccion" => Self::Writing,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Tech => "tech",
            Self::Strategy => "strategy",
            Self::Ui => "ui",
            Self::Writing => "writing",
        }
    }

    pub fn to_baml(self) -> BamlCommittee {
        match self {
            Self::None => BamlCommittee::NONE,
            Self::Tech => BamlCommittee::TECH,
            Self::Strategy => BamlCommittee::STRATEGY,
            Self::Ui => BamlCommittee::UI,
            Self::Writing => BamlCommittee::WRITING,
        }
    }
}

/// Deterministic parliamentary track classifier (Consent Calendar, Committee, Urgent, Plenary).
pub fn classify_track(
    reversible: bool,
    high_risk: bool,
    urgent: bool,
    committee: Committee,
) -> Track {
    if high_risk || !reversible {
        return Track::PlenaryColosseum;
    }
    if urgent {
        return Track::Urgent;
    }
    if committee != Committee::None {
        return Track::Committee;
    }
    Track::FastTrack
}

#[derive(Debug, Clone, Serialize)]
pub struct ChamberSpec {
    pub chamber: Chamber,
    pub harness: String,
    pub model: String,
    pub family: String,
    pub skills: Vec<String>,
}

/// Models come from `baml_src/catalog.json` (`chambers`); `guard` is the Rust rule set.
pub fn spec(chamber: Chamber) -> Result<ChamberSpec, String> {
    let skills = catalog::default_names(chamber.as_str())?;
    let model = match chamber {
        Chamber::Guard => catalog::ChamberModel {
            harness: "parlamento".into(),
            model: "reglas".into(),
            family: "Rust".into(),
        },
        _ => catalog::chamber_model(chamber.as_str())?,
    };
    Ok(ChamberSpec {
        chamber,
        harness: model.harness,
        model: model.model,
        family: model.family,
        skills,
    })
}
