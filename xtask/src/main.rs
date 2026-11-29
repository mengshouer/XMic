mod spdx;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .into()
}
fn hash(path: &Path) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(fs::read(path)?)))
}
fn run(command: &mut Command) -> Result<()> {
    let status = command.status()?;
    if !status.success() {
        return Err(format!("command failed: {status}").into());
    }
    Ok(())
}
fn version() -> Result<String> {
    let t: toml::Value = toml::from_str(&fs::read_to_string(root().join("Cargo.toml"))?)?;
    Ok(t["workspace"]["package"]["version"]
        .as_str()
        .ok_or("missing workspace version")?
        .into())
}
fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn check_webrtc() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
    };
    let base = option("--artifact-root").unwrap_or_else(|| root().join("artifacts/webrtc/win-x64"));
    let lock_path = option("--lock")
        .unwrap_or_else(|| root().join("native/webrtc-audio-processing/webrtc-lock.json"));
    let lock = json_file(&lock_path)?;
    let files = [
        ("xmic_webrtc_dsp.dll", "dllSha256"),
        ("WEBRTC_THIRD_PARTY_NOTICES.txt", "noticesSha256"),
        ("PROVENANCE.json", "provenanceSha256"),
    ];
    let expected: BTreeSet<_> = files.iter().map(|(n, _)| n.to_string()).collect();
    let actual: BTreeSet<_> = fs::read_dir(&base)?
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    if actual != expected {
        return Err("unexpected WebRTC artifact set".into());
    }
    for (name, key) in files {
        let p = base.join(name);
        if p.is_symlink() || hash(&p)? != lock[key].as_str().ok_or("missing artifact hash")? {
            return Err(format!("WebRTC hash mismatch: {name}").into());
        }
    }
    let p = json_file(&base.join("PROVENANCE.json"))?;
    if p["materials"]["webrtc"]["revision"] != lock["sourceRevision"]
        || p["materials"]["webrtc"]["depsBlob"] != lock["depsBlob"]
    {
        return Err("WebRTC provenance revision mismatch".into());
    }
    let expected_overlays: BTreeSet<&str> = [
        "native/webrtc-audio-processing/BUILD.gn",
        "native/webrtc-audio-processing/include/xmic_webrtc_dsp.h",
        "native/webrtc-audio-processing/src/xmic_webrtc_dsp.cc",
    ]
    .into_iter()
    .collect();
    let mut seen = BTreeSet::new();
    for item in p["materials"]["declaredOverlayInputs"]
        .as_array()
        .ok_or("missing overlay inputs")?
    {
        let path = item["path"].as_str().ok_or("bad overlay path")?;
        if !expected_overlays.contains(path) || !seen.insert(path) {
            return Err("unexpected or duplicate WebRTC overlay input".into());
        }
        let full = root().join(path).canonicalize()?;
        if !full.starts_with(root().canonicalize()?)
            || hash(&full)? != item["sha256"].as_str().ok_or("bad overlay hash")?
        {
            return Err(format!("WebRTC overlay mismatch: {path}").into());
        }
    }
    if seen != expected_overlays {
        return Err("incomplete WebRTC overlay input set".into());
    }
    if p["build"]["gnArgs"] != lock["gnArgs"]
        || p["build"]["target"] != lock["gnTarget"]
        || p["build"]["windowsSdkVersion"] != lock["windowsSdkVersion"]
        || p["materials"]["depotTools"]["revision"] != lock["depotToolsRevision"]
    {
        return Err("WebRTC build provenance differs from lock".into());
    }
    println!("WebRTC artifacts verified");
    Ok(())
}
fn license_files(base: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    for entry in fs::read_dir(base)? {
        let p = entry?.path();
        let name = p.file_name().unwrap().to_string_lossy().to_lowercase();
        if p.is_file()
            && [
                "license",
                "licence",
                "copying",
                "copyright",
                "notice",
                "patents",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            files.push(p);
        }
    }
    files.sort();
    Ok(files)
}
fn download_missing_license(package: &Value, destination: &Path) -> Result<Option<PathBuf>> {
    let base = Path::new(
        package["manifest_path"]
            .as_str()
            .ok_or("missing package manifest")?,
    )
    .parent()
    .unwrap();
    let info = base.join(".cargo_vcs_info.json");
    if !info.is_file() {
        return Ok(None);
    }
    let vcs = json_file(&info)?;
    let Some(revision) = vcs["git"]["sha1"].as_str() else {
        return Ok(None);
    };
    if revision.len() != 40 || !revision.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let Some(repo) = package["repository"]
        .as_str()
        .and_then(|r| r.strip_prefix("https://github.com/"))
    else {
        return Ok(None);
    };
    let repo = repo.trim_end_matches('/').trim_end_matches(".git");
    if repo.split('/').count() != 2 {
        return Ok(None);
    }
    let mut dir = PathBuf::from(vcs["path_in_vcs"].as_str().unwrap_or(""));
    loop {
        for name in [
            "LICENSE-MIT",
            "LICENSE-APACHE",
            "LICENSE",
            "LICENSE.md",
            "LICENSE.txt",
            "COPYING",
        ] {
            let path = dir.join(name).to_string_lossy().replace('\\', "/");
            let url = format!("https://raw.githubusercontent.com/{repo}/{revision}/{path}");
            let target = destination.join(format!(
                "{}-{}-{name}.txt",
                package["name"].as_str().unwrap(),
                package["version"].as_str().unwrap()
            ));
            let status = Command::new("curl.exe")
                .args([
                    "--disable",
                    "--fail",
                    "--silent",
                    "--location",
                    "--connect-timeout",
                    "5",
                    "--max-time",
                    "10",
                    "--output",
                ])
                .arg(&target)
                .arg(&url)
                .status()?;
            if status.success() {
                fs::write(
                    target.with_extension("source.json"),
                    serde_json::to_vec_pretty(&json!({"url":url,"sha256":hash(&target)?}))?,
                )?;
                return Ok(Some(target));
            }
            let _ = fs::remove_file(target);
        }
        if !dir.pop() {
            break;
        }
    }
    Ok(None)
}
fn prepare(online: bool) -> Result<()> {
    check_webrtc()?;
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--locked",
            "--filter-platform",
            "x86_64-pc-windows-msvc",
            "--format-version",
            "1",
        ])
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let meta: Value = serde_json::from_slice(&output.stdout)?;
    let packages: HashMap<_, _> = meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_str().unwrap(), p))
        .collect();
    let nodes: HashMap<_, _> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap(), n))
        .collect();
    let app = packages
        .values()
        .find(|p| p["name"] == "xmic-desktop")
        .ok_or("native application missing from workspace")?;
    let mut queue = VecDeque::from([app["id"].as_str().unwrap()]);
    let mut visited = HashSet::new();
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        for d in nodes[id]["deps"].as_array().unwrap() {
            if d["dep_kinds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["kind"] != "dev")
            {
                queue.push_back(d["pkg"].as_str().unwrap());
            }
        }
    }
    let out = root().join("artifacts/licenses");
    fs::create_dir_all(&out)?;
    let overrides = root().join("third-party/licenses/native");
    fs::create_dir_all(&overrides)?;
    let mut notice = String::from(
        "XMic Rust dependency notices\nGenerated from the locked Windows x64 release graph.\n\n",
    );
    let mut records = vec![];
    let mut mpl = vec![];
    let workspace_members: HashSet<_> = meta["workspace_members"]
        .as_array()
        .ok_or("workspace members missing from Cargo metadata")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut selected: Vec<_> = visited
        .iter()
        .map(|id| packages[id])
        .filter(|p| !workspace_members.contains(p["id"].as_str().unwrap()))
        .collect();
    selected.sort_by_key(|p| format!("{}@{}", p["name"], p["version"]));
    for p in selected {
        let name = p["name"].as_str().unwrap();
        let ver = p["version"].as_str().unwrap();
        let declared = p["license"]
            .as_str()
            .ok_or_else(|| format!("missing license: {name}@{ver}"))?;
        spdx::validate(declared, &format!("{name}@{ver}"))?;
        let base = Path::new(p["manifest_path"].as_str().unwrap())
            .parent()
            .unwrap();
        let mut files = license_files(base)?;
        if let Some(file) = p["license_file"].as_str() {
            let file = base.join(file).canonicalize()?;
            if !file.starts_with(base.canonicalize()?) {
                return Err("license file escaped package root".into());
            }
            if !files.contains(&file) {
                files.push(file);
            }
        }
        if files.is_empty() {
            for entry in fs::read_dir(&overrides)? {
                let file = entry?.path();
                let f = file.file_name().unwrap().to_string_lossy();
                if f.starts_with(&format!("{name}-{ver}-")) && f.ends_with(".txt") {
                    files.push(file);
                }
            }
        }
        if files.is_empty()
            && online
            && let Some(file) = download_missing_license(p, &overrides)?
        {
            files.push(file);
        }
        if files.is_empty() {
            return Err(format!("missing distributable license text: {name}@{ver}; run cargo xtask prepare --online to resolve a pinned source").into());
        }
        notice.push_str(&format!(
            "\n{}\nPackage: {name} {ver}\nLicense: {declared}\nRepository: {}\n",
            "-".repeat(72),
            p["repository"].as_str().unwrap_or("not declared")
        ));
        notice.push_str(&format!(
            "Authors: {}\n",
            p["authors"]
                .as_array()
                .map(|a| a
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        ));
        let mut licenses = vec![];
        for file in files {
            if file.starts_with(&overrides) {
                let source = json_file(&file.with_extension("source.json"))?;
                if hash(&file)? != source["sha256"].as_str().ok_or("override hash missing")? {
                    return Err(
                        format!("license override hash mismatch: {}", file.display()).into(),
                    );
                }
            }
            let bytes = fs::read(&file)?;
            let text = match String::from_utf8(bytes.clone()) {
                Ok(text) => text,
                Err(_) if name == "rav1e" && file.file_name().is_some_and(|f| f == "PATENTS") => {
                    bytes
                        .into_iter()
                        .map(|b| match b {
                            0x93 => '“',
                            0x94 => '”',
                            other => char::from(other),
                        })
                        .collect()
                }
                Err(error) => return Err(error.into()),
            };
            notice.push_str(&format!(
                "\n{}\n{}\n",
                file.file_name().unwrap().to_string_lossy(),
                text
            ));
            licenses.push(
                json!({"file":file.file_name().unwrap().to_string_lossy(),"sha256":hash(&file)?}),
            );
        }
        records.push(json!({"name":name,"version":ver,"license":declared,"texts":licenses}));
        if declared.contains("MPL-2.0") {
            mpl.push(json!({"name":name,"version":ver,"root":base}));
        }
    }
    fs::write(out.join("CARGO_THIRD_PARTY_NOTICES.txt"), notice)?;
    fs::write(
        out.join("release-inputs.json"),
        serde_json::to_vec_pretty(
            &json!({"version":version()?,"cargoLockSha256":hash(&root().join("Cargo.lock"))?,"cargoNoticesSha256":hash(&out.join("CARGO_THIRD_PARTY_NOTICES.txt"))?,"packages":records,"mplPackages":mpl}),
        )?,
    )?;
    println!("Prepared {} Rust dependency notices", records.len());
    Ok(())
}
fn next_version(current: &str, requested: &str) -> Result<String> {
    let parse = |s: &str| -> Result<[u64; 3]> {
        let values = s
            .split('.')
            .map(str::parse::<u64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let array: [u64; 3] = values
            .try_into()
            .map_err(|_| "version must contain three numeric components")?;
        if s != format!("{}.{}.{}", array[0], array[1], array[2]) {
            return Err("version must use canonical numeric components".into());
        }
        Ok(array)
    };
    let mut v = parse(current)?;
    match requested {
        "major" => {
            v[0] = v[0].checked_add(1).ok_or("version overflow")?;
            v[1] = 0;
            v[2] = 0;
        }
        "minor" => {
            v[1] = v[1].checked_add(1).ok_or("version overflow")?;
            v[2] = 0;
        }
        "patch" => {
            v[2] = v[2].checked_add(1).ok_or("version overflow")?;
        }
        explicit => {
            v = parse(explicit)?;
        }
    }
    Ok(format!("{}.{}.{}", v[0], v[1], v[2]))
}

fn main() {
    if let Err(error) = execute() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
fn execute() -> Result<()> {
    env::set_current_dir(root())?;
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("bump") => {
            let arg = args
                .get(1)
                .ok_or("usage: cargo xtask bump <patch|minor|major|MAJOR.MINOR.PATCH>")?;
            let old = version()?;
            let new = next_version(&old, arg)?;
            let manifest = root().join("Cargo.toml");
            let original = fs::read_to_string(&manifest)?;
            let section = original
                .find("[workspace.package]")
                .ok_or("workspace package missing")?;
            let needle = format!("version = \"{old}\"");
            let start = original[section..]
                .find(&needle)
                .ok_or("workspace version missing")?
                + section;
            let mut updated = original.clone();
            updated.replace_range(start..start + needle.len(), &format!("version = \"{new}\""));
            let lock_path = root().join("Cargo.lock");
            let original_lock = fs::read(&lock_path)?;
            fs::write(&manifest, updated)?;
            if let Err(error) =
                run(Command::new("cargo").args(["update", "--workspace", "--offline"]))
            {
                fs::write(&manifest, original)?;
                fs::write(lock_path, original_lock)?;
                return Err(error);
            }
            println!("Updated workspace version: {old} -> {new}");
        }
        Some("version") => println!("{}", version()?),
        Some("artifacts") => check_webrtc()?,
        Some("prepare") => prepare(args.iter().any(|a| a == "--online"))?,
        Some("test") => {
            prepare(false)?;
            run(Command::new("cargo").args(["fmt", "--check"]))?;
            run(Command::new("cargo").args([
                "clippy",
                "--workspace",
                "--all-targets",
                "--locked",
                "--",
                "-D",
                "warnings",
            ]))?;
            run(Command::new("cargo").args(["test", "--workspace", "--locked"]))?;
        }
        Some("bundle") => {
            prepare(false)?;
            run(Command::new("cargo").args([
                "build",
                "-p",
                "xmic-desktop",
                "--release",
                "--locked",
            ]))?;
            run(Command::new("powershell.exe").args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "scripts/package-native.ps1",
            ]))?;
            run(Command::new("powershell.exe").args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "scripts/verify-native-release.ps1",
                "-SkipUi",
            ]))?;
        }
        _ => {
            return Err(
                "usage: cargo xtask version | bump <version|patch|minor|major> | artifacts | prepare [--online] | test | bundle"
                    .into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_bumps_reset_dependent_components() {
        assert_eq!(next_version("0.4.4", "patch").unwrap(), "0.4.5");
        assert_eq!(next_version("0.4.4", "minor").unwrap(), "0.5.0");
        assert_eq!(next_version("0.4.4", "major").unwrap(), "1.0.0");
        assert_eq!(next_version("0.4.4", "2.3.4").unwrap(), "2.3.4");
    }
    #[test]
    fn version_input_rejects_noncanonical_or_incomplete_values() {
        for version in ["1.2", "1.2.3.4", "v1.2.3", "01.2.3", "1.2.3-alpha", "1.x.3"] {
            assert!(next_version("0.4.4", version).is_err(), "{version}");
        }
    }
}
