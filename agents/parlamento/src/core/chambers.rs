use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::baml_client::types::{
    Chamber as BamlChamber, Committee as BamlCommittee, Track as BamlTrack,
};
use crate::workspace::catalog;
use crate::workspace::census::Seat;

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
        if value.eq_ignore_ascii_case("lower_house")
            || value.eq_ignore_ascii_case("lower-house")
            || value.eq_ignore_ascii_case("camara_baja")
        {
            Some(Self::LowerHouse)
        } else if value.eq_ignore_ascii_case("senate") || value.eq_ignore_ascii_case("senado") {
            Some(Self::Senate)
        } else if value.eq_ignore_ascii_case("budget") || value.eq_ignore_ascii_case("presupuesto") {
            Some(Self::Budget)
        } else if value.eq_ignore_ascii_case("president")
            || value.eq_ignore_ascii_case("presidencia")
        {
            Some(Self::President)
        } else if value.eq_ignore_ascii_case("guard") || value.eq_ignore_ascii_case("guardia") {
            Some(Self::Guard)
        } else {
            None
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::LowerHouse => 0,
            Self::Senate => 1,
            Self::Budget => 2,
            Self::President => 3,
            Self::Guard => 4,
        }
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
        if value.eq_ignore_ascii_case("fast_track")
            || value.eq_ignore_ascii_case("fast-track")
            || value.eq_ignore_ascii_case("consent")
        {
            Some(Self::FastTrack)
        } else if value.eq_ignore_ascii_case("committee") || value.eq_ignore_ascii_case("comision")
        {
            Some(Self::Committee)
        } else if value.eq_ignore_ascii_case("urgent") || value.eq_ignore_ascii_case("urgente") {
            Some(Self::Urgent)
        } else if value.eq_ignore_ascii_case("plenary_colosseum")
            || value.eq_ignore_ascii_case("plenary")
            || value.eq_ignore_ascii_case("colosseum")
            || value.eq_ignore_ascii_case("pleno")
        {
            Some(Self::PlenaryColosseum)
        } else {
            None
        }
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
        if value.is_empty() || value.eq_ignore_ascii_case("none") {
            Some(Self::None)
        } else if value.eq_ignore_ascii_case("tech") || value.eq_ignore_ascii_case("tecnica") {
            Some(Self::Tech)
        } else if value.eq_ignore_ascii_case("strategy") || value.eq_ignore_ascii_case("estrategia")
        {
            Some(Self::Strategy)
        } else if value.eq_ignore_ascii_case("ui") || value.eq_ignore_ascii_case("design") {
            Some(Self::Ui)
        } else if value.eq_ignore_ascii_case("writing") || value.eq_ignore_ascii_case("redaccion") {
            Some(Self::Writing)
        } else {
            None
        }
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
    /// Identificador para `task_start` cuando difiere de `model` (censo).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// `catalog`, `recommended` (censo adoptado), `pinned` o `session`.
    pub source: String,
}

/// Models come from `baml_src/catalog.json` (`chambers`); `guard` is the Rust rule set.
pub fn spec(chamber: Chamber) -> Result<ChamberSpec, String> {
    seated_spec(chamber, None)
}

/// Like [`spec`], but a session seat (census or a user request) replaces the catalog model.
pub fn seated_spec(
    chamber: Chamber,
    seats: Option<&BTreeMap<String, Seat>>,
) -> Result<ChamberSpec, String> {
    let skills = catalog::default_names(chamber.as_str())?;
    if let Some(seat) = seats.and_then(|seats| seats.get(chamber.as_str())) {
        return Ok(ChamberSpec {
            chamber,
            harness: seat.harness.clone(),
            model: seat.model.clone(),
            family: seat.family.clone(),
            skills,
            slug: seat.slug.clone(),
            source: seat.source.clone(),
        });
    }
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
        slug: None,
        source: "catalog".into(),
    })
}
