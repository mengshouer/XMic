use std::{env, fs, path::PathBuf};
fn main() {
    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = dir.join("../..");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let manifest = dir.join("Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let manifest = fs::read_to_string(manifest).expect("read desktop renderer metadata");
    let gpui_version = manifest
        .lines()
        .find_map(|line| line.strip_prefix("gpui = { version = \"="))
        .and_then(|version| version.split_once('"').map(|(version, _)| version))
        .expect("GPUI renderer must have an exact version pin");
    println!("cargo:rustc-env=XMIC_GPUI_VERSION={gpui_version}");
    let notices = root.join("artifacts/licenses/CARGO_THIRD_PARTY_NOTICES.txt");
    println!("cargo:rerun-if-changed={}", notices.display());
    let text = fs::read_to_string(&notices).unwrap_or_else(|error| {
        assert!(env::var("PROFILE").as_deref()!=Ok("release"),"Release dependency notices are missing; run cargo xtask prepare: {error}");
        println!("cargo:warning=Dependency notices are unavailable in this development build; run cargo xtask prepare before distribution");
        "Dependency notices are not prepared. Run cargo xtask prepare before packaging.".into()
    });
    fs::write(out.join("cargo-notices.txt"), text).expect("stage embedded notices");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        if env::var("PROFILE").as_deref() == Ok("release") {
            let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
            assert!(
                features.split(',').any(|feature| feature == "crt-static"),
                "Windows release builds require the static CRT configuration"
            );
        }
        let version = env::var("CARGO_PKG_VERSION").unwrap();
        let parts: Vec<_> = version.split('.').collect();
        assert_eq!(parts.len(), 3);
        let icon = dir
            .join("assets/icon.ico")
            .to_string_lossy()
            .replace('\\', "\\\\");
        let inactive_icon = dir
            .join("assets/icon-inactive.ico")
            .to_string_lossy()
            .replace('\\', "\\\\");
        let rc = format!(
            r#"1 ICON "{icon}"
2 ICON "{inactive_icon}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904b0"
  BEGIN
   VALUE "CompanyName", "XMic"
   VALUE "FileDescription", "XMic native microphone processor"
   VALUE "FileVersion", "{version}"
   VALUE "InternalName", "XMic"
   VALUE "OriginalFilename", "XMic.exe"
   VALUE "ProductName", "XMic"
   VALUE "ProductVersion", "{version}"
   VALUE "XMicUpdateProtocol", "2"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"#,
            major = parts[0],
            minor = parts[1],
            patch = parts[2]
        );
        let resource = out.join("xmic.rc");
        fs::write(&resource, rc).expect("write version resource");
        println!("cargo:rerun-if-changed=assets/icon.ico");
        println!("cargo:rerun-if-changed=assets/icon-inactive.ico");
        embed_resource::compile(&resource, embed_resource::NONE)
            .manifest_required()
            .expect("compile XMic resources");
        let manifest = dir.join("windows.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
