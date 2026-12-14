use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct VideoPart {
    #[serde(rename = "videoID")]
    pub video_id: String,
    pub cid: String,
}

impl VideoPart {
    pub fn is_valid(&self) -> bool {
        Self::valid_video_id(&self.video_id) && Self::valid_cid(&self.cid)
    }

    pub fn valid_video_id(video_id: &str) -> bool {
        video_id.len() == 12
            && video_id.starts_with("BV")
            && video_id.as_bytes()[2..]
                .iter()
                .all(u8::is_ascii_alphanumeric)
    }

    pub fn valid_cid(cid: &str) -> bool {
        matches!(cid.as_bytes().first(), Some(b'1'..=b'9'))
            && cid.bytes().all(|byte| byte.is_ascii_digit())
            && cid.parse::<u64>().is_ok()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Sponsor,
    Selfpromo,
    ExclusiveAccess,
    Interaction,
    PoiHighlight,
    Intro,
    Outro,
    Preview,
    Padding,
    Filler,
    MusicOfftopic,
    Jumpscare,
}

impl Category {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Sponsor => "sponsor",
            Self::Selfpromo => "selfpromo",
            Self::ExclusiveAccess => "exclusive_access",
            Self::Interaction => "interaction",
            Self::PoiHighlight => "poi_highlight",
            Self::Intro => "intro",
            Self::Outro => "outro",
            Self::Preview => "preview",
            Self::Padding => "padding",
            Self::Filler => "filler",
            Self::MusicOfftopic => "music_offtopic",
            Self::Jumpscare => "jumpscare",
        }
    }

    pub fn supports(&self, action: &str) -> bool {
        match self {
            Self::Sponsor | Self::Selfpromo => matches!(action, "skip" | "mute" | "full"),
            Self::ExclusiveAccess => action == "full",
            Self::PoiHighlight => action == "poi",
            Self::Interaction | Self::Intro | Self::Outro | Self::Preview | Self::Filler => {
                matches!(action, "skip" | "mute")
            }
            Self::Padding | Self::MusicOfftopic => action == "skip",
            Self::Jumpscare => action == "mute",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Skip,
    Mute,
    Full,
    Poi,
}

impl Action {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Mute => "mute",
            Self::Full => "full",
            Self::Poi => "poi",
        }
    }

    pub fn valid_interval(&self, [start, end]: [f64; 2], duration: f64) -> bool {
        start >= 0.0
            && end <= duration
            && match self {
                Self::Skip | Self::Mute => start < end,
                Self::Full => start == 0.0 && end == 0.0,
                Self::Poi => start == end,
            }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub cid: String,
    #[serde(rename = "UUID")]
    pub uuid: String,
    pub segment: [f64; 2],
    pub category: String,
    pub action_type: String,
    pub video_duration: f64,
    pub votes: i64,
    pub locked: i64,
    pub source: &'static str,
}
