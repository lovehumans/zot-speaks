//! Hugging Face cache locations. We read the cache directly; we never download (local-only).

use std::path::PathBuf;

/// The HF hub cache directory, matching the precedence `ptts` uses for cache-only resolution:
/// `HF_HUB_CACHE`, the older spelling `HUGGINGFACE_HUB_CACHE`, `HF_HOME`, `XDG_CACHE_HOME`, home
/// (`ptts-0.10.1/src/hub.rs`, `env::cache_dir`).
pub fn hf_hub() -> PathBuf {
    for name in ["HF_HUB_CACHE", "HUGGINGFACE_HUB_CACHE"] {
        if let Ok(dir) = std::env::var(name) {
            return PathBuf::from(dir);
        }
    }
    if let Ok(dir) = std::env::var("HF_HOME") {
        return PathBuf::from(dir).join("hub");
    }
    if let Ok(dir) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(dir).join("huggingface").join("hub");
    }
    // The same fallback `ptts` uses, and the one that survives a box with no `HOME`: edition 2024's
    // `home_dir` reads the passwd entry when the variable is empty, where a hand read of `HOME`
    // yielded an empty first component and a hub path relative to whatever the cwd happened to be.
    std::env::home_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(".cache")
        .join("huggingface")
        .join("hub")
}

/// A repo id such as `gradium/phonon` becomes its cache folder name.
pub fn repo_dir(hub: &std::path::Path, repo: &str) -> PathBuf {
    hub.join(format!("models--{}", repo.replace('/', "--")))
}
