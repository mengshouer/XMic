use std::{env, path::PathBuf};

fn main() {
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("target architecture");
    assert_eq!(
        arch, "x86_64",
        "XMic currently distributes only Windows x64 DSP artifacts"
    );
    let dll = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../artifacts/webrtc/win-x64/xmic_webrtc_dsp.dll");
    assert!(
        dll.is_file(),
        "bundled WebRTC DSP artifact is missing: {}",
        dll.display()
    );
    println!("cargo:rerun-if-changed={}", dll.display());
    println!("cargo:rustc-env=XMIC_EMBEDDED_DSP_PATH={}", dll.display());
}
