fn main() {
    // The updater's public key, for the code that checks signed manifests and APKs on every
    // platform (src/update): the one in tauri.conf.json, which the desktop updater plugin uses too.
    println!("cargo:rerun-if-changed=tauri.conf.json");
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("tauri.conf.json").expect("tauri.conf.json"))
            .expect("tauri.conf.json is JSON");
    let pubkey = config
        .pointer("/plugins/updater/pubkey")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    println!("cargo:rustc-env=FREEDROP_UPDATER_PUBKEY={pubkey}");
    tauri_build::build()
}
