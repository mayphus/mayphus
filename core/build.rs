use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let personas_dir = manifest_dir.join("../personas");
    println!("cargo:rerun-if-changed={}", personas_dir.display());

    let mut files: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir(&personas_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    println!("cargo:rerun-if-changed={}", path.display());
                    files.push(name.to_string());
                }
            }
        }
    }
    files.sort();

    let mut out = String::from("const EMBEDDED_PERSONAS_JSON: &[(&str, &str)] = &[\n");
    for name in &files {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        out.push_str(&format!(
            "    (\"{escaped}\", include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../personas/{escaped}\"))),\n"
        ));
    }
    out.push_str("];\n");

    let out_path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("embedded_personas.rs");
    fs::write(&out_path, out).expect("write embedded_personas.rs");
}
