fn main() {
    println!("cargo:rerun-if-changed=build/whisper");
    let dir = std::fs::canonicalize("build/whisper").expect("Run tools/setup-voice first");
    println!("cargo:rustc-link-search=native={}", dir.display());
    for l in ["whisper", "ggml", "ggml-cpu", "ggml-base"] {
        println!("cargo:rustc-link-lib=static={l}");
    }
    for l in ["stdc++", "gomp", "atspi"] {
        println!("cargo:rustc-link-lib={l}");
    }
}
