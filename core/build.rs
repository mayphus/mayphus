use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=MAYPHUS_PROFILE");

    let profile = env::var("MAYPHUS_PROFILE")
        .unwrap_or_default()
        .trim()
        .to_string();
    let profile = if profile.is_empty() {
        "default".to_string()
    } else {
        profile
    };

    if !profile
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        panic!(
            "Invalid MAYPHUS_PROFILE={profile:?}: use only ASCII letters, digits, '-' or '_'"
        );
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let out_file = out_dir.join("build_profile.json");

    let profile_json = if profile == "default" {
        "{}".to_string()
    } else {
        let profile_path = manifest_dir
            .parent()
            .unwrap()
            .join("profiles")
            .join(format!("{profile}.json"));
        println!("cargo:rerun-if-changed={}", profile_path.display());
        fs::read_to_string(&profile_path).unwrap_or_else(|err| {
            panic!(
                "MAYPHUS_PROFILE={profile:?} failed to read {}: {err}",
                profile_path.display()
            )
        })
    };

    println!("cargo:rustc-env=MAYPHUS_BUILD_PROFILE={profile}");
    fs::write(&out_file, profile_json).expect("failed to write build_profile.json");
}
