//! Convert legacy backend error strings into stable plugin issue codes.

use veyrix_proto::PluginIssue;

const MESSAGE_CODES: &[(&str, &str)] = &[
    (
        "no trusted plugin catalog signing key is configured",
        "plugin_trust_key_missing",
    ),
    (
        "no trusted official plugin signing key is configured",
        "plugin_trust_key_missing",
    ),
    (
        "no trusted plugin catalog signing key",
        "plugin_trust_key_missing",
    ),
    (
        "no trusted official plugin signing key",
        "plugin_trust_key_missing",
    ),
    (
        "plugin catalog download failed",
        "plugin_catalog_download_failed",
    ),
    (
        "plugin catalog verification failed",
        "plugin_catalog_verification_failed",
    ),
    (
        "plugin catalog cache failed verification",
        "plugin_catalog_cache_verification_failed",
    ),
    (
        "plugin catalog cache is unavailable",
        "plugin_catalog_cache_unavailable",
    ),
    (
        "plugin catalog could not be repaired",
        "plugin_catalog_repair_failed",
    ),
    (
        "plugin catalog could not be committed",
        "plugin_catalog_commit_failed",
    ),
    (
        "plugin catalog policy could not be published",
        "plugin_catalog_policy_publish_failed",
    ),
    ("plugin market cache failed", "plugin_market_cache_failed"),
    (
        "plugin package download failed",
        "plugin_package_download_failed",
    ),
    (
        "plugin download directory is unavailable",
        "plugin_download_dir_unavailable",
    ),
    (
        "plugin download file is unavailable",
        "plugin_download_file_unavailable",
    ),
];

const CODE_PREFIXES: &[&str] = &[
    "plugin_catalog_recovery_baseline_required",
    "plugin_catalog_changed_during_download",
    "plugin_package_cache_invalid",
    "plugin_catalog_security_floor_corrupt",
    "plugin_catalog_missing_legacy_floor",
    "plugin_catalog_weaker_legacy_policy",
    "plugin_catalog_replay",
    "plugin_catalog_sequence_conflict",
    "plugin_catalog_wrong_schema",
    "plugin_catalog_v2_refresh_required",
    "plugin_catalog_marker_corrupt",
    "plugin_catalog_marker_unavailable",
    "plugin_catalog_security_floor_unavailable",
    "plugin_catalog_security_floor_write_failed",
    "plugin_catalog_marker_write_failed",
    "plugin_catalog_policy_plugin_missing",
    "plugin_catalog_policy_snapshot_mismatch",
    "catalog_policy_unavailable",
    "plugin_version_blocked",
    "plugin_version_below_minimum",
    "plugin_market_refresh_busy",
    "plugin_market_operation_busy",
    "plugin_catalog_recovery_checkpoint_quarantine_failed",
    "plugin_market_version_invalid",
];

pub(crate) fn from_message(message: &str) -> PluginIssue {
    let trimmed = message.trim();
    for (prefix, code) in MESSAGE_CODES {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let detail = rest.trim_start_matches(':').trim();
            return if detail.is_empty() {
                PluginIssue::code(*code)
            } else {
                PluginIssue::with_detail(*code, detail)
            };
        }
    }
    for code in CODE_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(code) {
            let detail = rest.trim_start_matches(':').trim();
            return if detail.is_empty() {
                PluginIssue::code(*code)
            } else {
                PluginIssue::with_detail(*code, detail)
            };
        }
    }
    if trimmed.is_empty() {
        PluginIssue::code("plugin_error")
    } else {
        PluginIssue::with_detail("plugin_error", trimmed)
    }
}

pub(crate) fn for_plugin(plugin_id: &str, message: &str) -> PluginIssue {
    let mut issue = from_message(message);
    issue.plugin_id = Some(plugin_id.to_owned());
    issue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_messages_become_stable_codes_with_detail() {
        let issue = from_message("plugin catalog download failed: timeout");
        assert_eq!(issue.code, "plugin_catalog_download_failed");
        assert_eq!(issue.detail.as_deref(), Some("timeout"));

        let issue = from_message("no trusted official plugin signing key is configured");
        assert_eq!(issue.code, "plugin_trust_key_missing");
        assert!(issue.detail.is_none());
    }

    #[test]
    fn known_code_prefixes_keep_their_detail() {
        let issue = from_message("plugin_catalog_replay");
        assert_eq!(issue.code, "plugin_catalog_replay");
        assert!(issue.detail.is_none());

        let issue = from_message("catalog_policy_unavailable: cache missing");
        assert_eq!(issue.code, "catalog_policy_unavailable");
        assert_eq!(issue.detail.as_deref(), Some("cache missing"));
    }

    #[test]
    fn every_mapping_table_entry_produces_its_stable_code() {
        for (message, code) in MESSAGE_CODES {
            assert_eq!(from_message(message).code, *code, "message: {message}");
            assert_eq!(
                from_message(&format!("{message}: extra detail")).code,
                *code,
                "message with detail: {message}"
            );
        }
        for code in CODE_PREFIXES {
            assert_eq!(from_message(code).code, *code, "code: {code}");
            assert_eq!(
                from_message(&format!("{code}: extra detail")).code,
                *code,
                "code with detail: {code}"
            );
        }
    }

    #[test]
    fn unknown_errors_keep_the_original_message_as_detail() {
        let issue = from_message("something unexpected happened");
        assert_eq!(issue.code, "plugin_error");
        assert_eq!(
            issue.detail.as_deref(),
            Some("something unexpected happened")
        );

        let issue = for_plugin("official.traffic-monitor", "plugin_catalog_replay");
        assert_eq!(issue.plugin_id.as_deref(), Some("official.traffic-monitor"));
        assert_eq!(issue.code, "plugin_catalog_replay");
    }
}
