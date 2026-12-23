//! Host-platform detection shared by config validation and the runner.

/// Platform image value that selects host execution instead of a container.
pub const HOST_PLATFORM_IMAGE: &str = "-self-hosted";

/// Reports whether `image` selects host execution.
///
/// Surrounding Unicode whitespace is ignored and the comparison matches
/// Unicode simple case folding. The leading hyphen is part of the token.
///
/// Mirrors `pkg/common/host_platform.go:14` @9ae6f10. The allowlist check for
/// an untrusted project `.actrc` and the runner both call this so a spelling
/// the runner treats as host mode cannot pass the allowlist.
pub fn is_host_platform(image: &str) -> bool {
    let trimmed = image.trim();
    let mut folded = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            // U+017F LATIN SMALL LETTER LONG S folds to ASCII 's' in Unicode
            // simple case folding, matching Go's strings.EqualFold.
            '\u{017f}' => folded.push('s'),
            _ => folded.extend(ch.to_lowercase()),
        }
    }
    folded == HOST_PLATFORM_IMAGE
}

#[cfg(test)]
mod tests {
    use super::is_host_platform;

    #[test]
    fn accepts_host_platform_spellings() {
        let host = [
            "-self-hosted",
            "-SELF-HOSTED",
            "-Self-Hosted",
            "-self-HOSTED",
            " -self-hosted",
            "-self-hosted ",
            "\t-SELF-HOSTED\r\n",
            "\u{00a0}-SELF-HOSTED\u{00a0}",
            "-\u{017f}elf-hosted",
            "-self-ho\u{017f}ted",
            "-\u{017f}ELF-ho\u{017f}TED",
        ];
        for image in host {
            assert!(is_host_platform(image), "expected host platform: {image:?}");
        }
    }

    #[test]
    fn rejects_lookalike_images() {
        let other = [
            "",
            "self-hosted",
            "-self-hosted-extra",
            "-self-hosted=more",
            "node:16-buster-slim",
            "-\u{ff53}elf-hosted",
            "-self\u{2010}hosted",
            "-SELF-HOSTED\u{200b}",
            "\u{feff}-SELF-HOSTED",
        ];
        for image in other {
            assert!(
                !is_host_platform(image),
                "unexpected host platform: {image:?}"
            );
        }
    }
}
