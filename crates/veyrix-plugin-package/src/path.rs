use crate::error::PackageError;

const MAX_PATH_BYTES: usize = 240;
const MAX_SEGMENT_BYTES: usize = 100;

pub(crate) fn validate_path(value: &str) -> Result<String, PackageError> {
    if value.is_empty()
        || value.len() > MAX_PATH_BYTES
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_control)
    {
        return Err(PackageError::UnsafePath);
    }
    let mut canonical = String::with_capacity(value.len());
    for segment in value.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.len() > MAX_SEGMENT_BYTES
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || segment.contains("..")
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
            || windows_reserved(segment)
        {
            return Err(PackageError::UnsafePath);
        }
        if !canonical.is_empty() {
            canonical.push('/');
        }
        canonical.push_str(segment);
    }
    Ok(canonical)
}

fn windows_reserved(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "clock$")
        || stem
            .strip_prefix("com")
            .is_some_and(|suffix| (1..=9).contains(&suffix.parse::<u8>().unwrap_or(0)))
        || stem
            .strip_prefix("lpt")
            .is_some_and(|suffix| (1..=9).contains(&suffix.parse::<u8>().unwrap_or(0)))
}

pub(crate) fn collision_key(value: &str) -> String {
    value.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_paths_are_accepted_and_windows_traps_are_rejected() {
        assert_eq!(validate_path("ui/index.html").unwrap(), "ui/index.html");
        assert_eq!(
            validate_path("ui/assets/chunk-1.js").unwrap(),
            "ui/assets/chunk-1.js"
        );
        for value in [
            "",
            "/ui/index.html",
            "../worker.exe",
            "ui/../worker.exe",
            "ui\\index.html",
            "C:/worker.exe",
            "ui/index.html:stream",
            "ui/.",
            "ui/",
            "ui//index.html",
            "ui/worker..exe",
            "ui/nul.html",
            "ui/com1.txt",
            "ui/index.html.",
            "ui/index html",
        ] {
            assert!(validate_path(value).is_err(), "accepted {value:?}");
        }
    }
}
