use serde::{Deserialize, Serialize};

pub const HISTORY_VERSION: u16 = 1;
pub const MAX_HISTORY_REQUEST_BYTES: usize = 2 * 1024;
pub const MAX_HISTORY_RESPONSE_BYTES: usize = 64 * 1024;
pub const HISTORY_PAGE_SIZE: usize = 30;
pub const HISTORY_PIPE: &str = r"\\.\pipe\Veyrix.History.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRequest {
    pub version: u16,
    pub query: HistoryQuery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryQuery {
    Overview {
        range: HistoryRange,
    },
    Episodes {
        range: HistoryRange,
        date: Option<String>,
        before: Option<EpisodeCursor>,
    },
    EpisodeDetails {
        id: String,
        after: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRange {
    Today,
    #[serde(rename = "last_7_days", alias = "last7_days")]
    Last7Days,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpisodeCursor {
    pub started_at_ms: i64,
    pub id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAvailability {
    Available,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HistoryResponse {
    Overview {
        availability: HistoryAvailability,
        days: Vec<HistoryDay>,
    },
    Episodes {
        availability: HistoryAvailability,
        episodes: Vec<Episode>,
        next: Option<EpisodeCursor>,
    },
    EpisodeDetails {
        availability: HistoryAvailability,
        episode: Episode,
        steps: Vec<RecoveryStep>,
        next: Option<i64>,
    },
    Error {
        code: HistoryError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryError {
    UnsupportedVersion,
    InvalidRequest,
    Unavailable,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryDay {
    pub date: String,
    pub interruptions: Option<u32>,
    pub confirmed_recoveries: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Episode {
    pub id: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub elapsed_ms: Option<i64>,
    pub origin: EpisodeOrigin,
    pub state: EpisodeState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryStep {
    pub seq: i64,
    pub happened_at_ms: i64,
    pub kind: StepKind,
    pub result: StepResult,
}

// The same fixed values are used on the wire and in SQLite.
macro_rules! history_codes {
    ($name:ident { $($variant:ident => $code:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $code)] $variant),+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $code),+ }
            }
        }

        impl std::str::FromStr for $name {
            type Err = ();

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $($code => Ok(Self::$variant),)+
                    _ => Err(()),
                }
            }
        }
    };
}

history_codes!(EpisodeOrigin {
    ObservedTransition => "observed_transition",
    InitialFault => "initial_fault",
});

history_codes!(EpisodeState {
    Recovering => "recovering",
    AttentionRequired => "attention_required",
    RecoveredWithGuard => "recovered_with_guard",
    RecoveredObserved => "recovered_observed",
    RecoveredWithUserAction => "recovered_with_user_action",
    ObservationEnded => "observation_ended",
});

history_codes!(StepKind {
    WifiReconnect => "wifi_reconnect",
    WifiReclaim => "wifi_reclaim",
    WifiDisconnect => "wifi_disconnect",
    PortalAuth => "portal_auth",
    PortalRecheck => "portal_recheck",
    InternetVerified => "internet_verified",
    SafetyPaused => "safety_paused",
});

history_codes!(StepResult {
    Issued => "issued",
    Skipped => "skipped",
    Failed => "failed",
    Accepted => "accepted",
    AlreadyOnline => "already_online",
    RejectedCredentials => "rejected_credentials",
    SubmissionUnknown => "submission_unknown",
    LoginRequired => "login_required",
    Online => "online",
    Paused => "paused",
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_requests_allow_only_named_queries_and_fields() {
        let request = r#"{"version":1,"query":{"type":"overview","range":"today"}}"#;
        assert_eq!(
            serde_json::from_str::<HistoryRequest>(request)
                .unwrap()
                .query,
            HistoryQuery::Overview {
                range: HistoryRange::Today
            }
        );

        let week = r#"{"version":1,"query":{"type":"overview","range":"last_7_days"}}"#;
        assert_eq!(
            serde_json::from_str::<HistoryRequest>(week).unwrap().query,
            HistoryQuery::Overview {
                range: HistoryRange::Last7Days
            }
        );
        assert_eq!(
            serde_json::to_string(&HistoryRange::Last7Days).unwrap(),
            r#""last_7_days""#
        );

        for query in [
            r#"{"type":"overview","range":"today","sql":"invalid"}"#,
            r#"{"type":"overview","range":"last_14_days"}"#,
            r#"{"type":"write"}"#,
        ] {
            let input = format!(r#"{{"version":1,"query":{query}}}"#);
            assert!(serde_json::from_str::<HistoryRequest>(&input).is_err());
        }
    }
}
