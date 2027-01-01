use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::env;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const SCHEMA_VERSION: u64 = 1;

fn main() {
    if let Err(error) = run() {
        eprintln!("moss-ledger: {error}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let ledger_path = take_global_file(&mut args)?;
    let (command, rest) = args.split_first().ok_or_else(|| input_error(usage()))?;
    // Follow a link, so that saving replaces the file it names and not the link.
    let ledger_path = fs::canonicalize(&ledger_path).unwrap_or(ledger_path);
    match command.as_str() {
        "init" if rest.is_empty() => {
            if ledger_path.exists() {
                return Err(input_error(format!(
                    "{} already exists; refusing to overwrite it",
                    ledger_path.display()
                ))
                .into());
            }
            save_ledger(&ledger_path, &empty_ledger())?;
            println!("initialized {}", ledger_path.display());
        }
        "record-build" => {
            let (package, options) = rest
                .split_first()
                .ok_or_else(|| input_error("record-build requires a package name"))?;
            let record = parse_build_options(options)?;
            let entry = build_record(package, record)?;
            let _lock = lock_ledger(&ledger_path)?;
            let mut ledger = load_ledger(&ledger_path)?;
            ledger["builds"]
                .as_array_mut()
                .ok_or_else(|| input_error("ledger builds field is not an array"))?
                .push(entry.clone());
            save_ledger(&ledger_path, &ledger)?;
            println!("recorded build {}", entry["package"].as_str().unwrap_or(""));
        }
        "vendor-check" => {
            let (vendor_dir, options) = rest
                .split_first()
                .ok_or_else(|| input_error("vendor-check requires a vendor directory"))?;
            let lockfile = parse_lockfile_option(options)?;
            let entry = vendor_record(Path::new(vendor_dir), lockfile.as_deref())?;
            let _lock = lock_ledger(&ledger_path)?;
            let mut ledger = load_ledger(&ledger_path)?;
            let comparison = compare_with_last(&ledger, &entry);
            ledger["vendor_states"]
                .as_array_mut()
                .ok_or_else(|| input_error("ledger vendor_states field is not an array"))?
                .push(entry.clone());
            save_ledger(&ledger_path, &ledger)?;
            println!(
                "recorded vendor tree {} ({} files, {} bytes)",
                entry["sha256"].as_str().unwrap_or("unknown"),
                entry["file_count"].as_u64().unwrap_or(0),
                entry["total_bytes"].as_u64().unwrap_or(0)
            );
            println!("{comparison}");
        }
        "show" if rest.is_empty() => {
            if !ledger_path.exists() {
                return Err(input_error(format!("no ledger at {}", ledger_path.display())).into());
            }
            let ledger = load_ledger(&ledger_path)?;
            println!("{}", serde_json::to_string_pretty(&ledger)?);
        }
        "help" | "--help" | "-h" if rest.is_empty() => println!("{}", usage()),
        _ => return Err(input_error(usage()).into()),
    }
    Ok(())
}

#[derive(Default)]
struct BuildOptions {
    version: Option<String>,
    build_system: Option<String>,
    configure_flags: Option<String>,
    target: Option<String>,
    artifacts: Vec<PathBuf>,
}

fn take_global_file(args: &mut Vec<String>) -> Result<PathBuf, Box<dyn Error>> {
    let mut ledger = env::var_os("MOSS_LEDGER_FILE").map(PathBuf::from);
    if args.first().is_some_and(|arg| arg == "--file") {
        if args.len() < 2 {
            return Err(input_error("--file requires a path").into());
        }
        ledger = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    } else if args.first().is_some_and(|arg| arg.starts_with("--file=")) {
        let value = args.remove(0);
        let path = &value[7..];
        if path.is_empty() {
            return Err(input_error("--file requires a path").into());
        }
        ledger = Some(PathBuf::from(path));
    }
    Ok(ledger.unwrap_or_else(|| PathBuf::from("moss-ledger.json")))
}

fn parse_build_options(args: &[String]) -> Result<BuildOptions, Box<dyn Error>> {
    let mut options = BuildOptions::default();
    let mut i = 0;
    while i < args.len() {
        let value = args
            .get(i + 1)
            .ok_or_else(|| input_error(format!("{} requires a value", args[i])))?
            .clone();
        match args[i].as_str() {
            "--version" => options.version = Some(value),
            "--system" => options.build_system = Some(value),
            "--configure-flags" => options.configure_flags = Some(value),
            "--target" => options.target = Some(value),
            "--artifact" => options.artifacts.push(PathBuf::from(value)),
            option => {
                return Err(input_error(format!("unknown record-build option {option}")).into())
            }
        }
        i += 2;
    }
    if options.build_system.is_none() {
        return Err(input_error("record-build requires --system").into());
    }
    Ok(options)
}

fn parse_lockfile_option(args: &[String]) -> Result<Option<PathBuf>, Box<dyn Error>> {
    match args {
        [] => Ok(None),
        [flag, value] if flag == "--lockfile" => Ok(Some(PathBuf::from(value))),
        _ => Err(input_error("vendor-check accepts only --lockfile PATH").into()),
    }
}

fn build_record(package: &str, options: BuildOptions) -> Result<Value, Box<dyn Error>> {
    if package.is_empty() {
        return Err(input_error("package name cannot be empty").into());
    }
    let mut artifacts = Vec::new();
    for path in options.artifacts {
        let metadata = fs::metadata(&path)?;
        if !metadata.is_file() {
            return Err(input_error(format!(
                "artifact is not a regular file: {}",
                path.display()
            ))
            .into());
        }
        artifacts.push(json!({
            "path": path.display().to_string(),
            "size_bytes": metadata.len(),
            "sha256": sha256_file(&path)?,
        }));
    }
    let (rustc, rustc_host) = rustc_details();
    Ok(json!({
        "recorded_unix_seconds": unix_time(),
        "package": package,
        "version": options.version,
        "build_system": options.build_system,
        "configure_flags": options.configure_flags,
        "build_flags": {
            "CFLAGS": env::var("CFLAGS").unwrap_or_default(),
            "CXXFLAGS": env::var("CXXFLAGS").unwrap_or_default(),
            "LDFLAGS": env::var("LDFLAGS").unwrap_or_default(),
            "RUSTFLAGS": env::var("RUSTFLAGS").unwrap_or_default(),
        },
        "rustc": rustc,
        "target": options.target
            .or_else(|| env::var("CARGO_BUILD_TARGET").ok())
            .or(rustc_host)
            .unwrap_or_else(|| "unknown".into()),
        "artifacts": artifacts,
    }))
}

fn rustc_details() -> (String, Option<String>) {
    let Ok(output) = Command::new("rustc").arg("-vV").output() else {
        return ("unavailable".into(), None);
    };
    if !output.status.success() {
        return ("unavailable".into(), None);
    }
    let details = String::from_utf8_lossy(&output.stdout);
    let version = details.lines().next().unwrap_or("unavailable").to_owned();
    let host = details
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_owned));
    (version, host)
}

fn vendor_record(vendor_dir: &Path, lockfile: Option<&Path>) -> Result<Value, Box<dyn Error>> {
    let root = vendor_dir.canonicalize()?;
    if !root.is_dir() {
        return Err(input_error(format!("not a directory: {}", root.display())).into());
    }
    let mut files = Vec::new();
    collect_vendor_files(&root, &mut files)?;
    // Names are hashed as the bytes they are. Turned into text, different names could become
    // the same one, and a file could be exchanged without changing the digest.
    let name = |path: &Path| -> Vec<u8> {
        let relative = path.strip_prefix(&root).unwrap_or(path);
        relative.as_os_str().as_bytes().to_vec()
    };
    files.sort_by_key(|path| name(path));

    let mut hasher = Sha256::new();
    let mut total_bytes = 0u64;
    for path in &files {
        let relative = name(path);
        let metadata = fs::metadata(path)?;
        hasher.update((relative.len() as u64).to_be_bytes());
        hasher.update(&relative);
        hasher.update(metadata.len().to_be_bytes());
        let mut file = File::open(path)?;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        total_bytes = total_bytes.saturating_add(metadata.len());
    }

    let lockfile_record = match lockfile {
        Some(path) => Some(json!({
            "path": path.display().to_string(),
            "sha256": sha256_file(path)?,
        })),
        None => None,
    };
    Ok(json!({
        "recorded_unix_seconds": unix_time(),
        "path": root.display().to_string(),
        "file_count": files.len(),
        "total_bytes": total_bytes,
        "sha256": hex(&hasher.finalize()),
        "cargo_lock": lockfile_record,
    }))
}

fn collect_vendor_files(current: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("vendor tree contains symlink: {}", path.display()),
            ));
        } else if file_type.is_dir() {
            collect_vendor_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("vendor tree contains unsupported entry: {}", path.display()),
            ));
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, Box<dyn Error>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

fn empty_ledger() -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "project_name": "MOSS",
        "builds": [],
        "vendor_states": [],
    })
}

fn load_ledger(path: &Path) -> Result<Value, Box<dyn Error>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(empty_ledger()),
        Err(error) => return Err(format!("{}: {error}", path.display()).into()),
    };
    let ledger: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if ledger["schema_version"].as_u64() != Some(SCHEMA_VERSION)
        || !ledger["builds"].is_array()
        || !ledger["vendor_states"].is_array()
    {
        return Err(input_error("unsupported or malformed ledger schema").into());
    }
    Ok(ledger)
}

fn ledger_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Keeps other `moss-ledger` processes from changing the ledger until the result is dropped.
/// Packages are often built in parallel, and a record added between another process's read
/// and its write would be lost. The lock is on the folder, because saving replaces the file.
fn lock_ledger(path: &Path) -> io::Result<File> {
    let dir = ledger_dir(path);
    fs::create_dir_all(dir)?;
    let lock = File::open(dir)?;
    lock.lock()?;
    Ok(lock)
}

/// Says whether a vendored tree still is what the ledger recorded last for the same folder.
fn compare_with_last(ledger: &Value, entry: &Value) -> String {
    let states = ledger["vendor_states"].as_array().map(Vec::as_slice);
    let last = states
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|state| state["path"] == entry["path"]);
    match last {
        None => "first record of this folder".into(),
        Some(last) if last["sha256"] == entry["sha256"] => "unchanged since the last record".into(),
        Some(last) => format!(
            "CHANGED since the last record, which was {}",
            last["sha256"].as_str().unwrap_or("unknown")
        ),
    }
}

fn save_ledger(path: &Path, ledger: &Value) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(ledger_dir(path))?;
    let bytes = serde_json::to_vec_pretty(ledger)?;
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        // The new file takes the place of the old one, which may have been opened to others.
        if let Ok(previous) = fs::metadata(path) {
            file.set_permissions(previous.permissions())?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write_result?;
    Ok(())
}

fn unix_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn usage() -> &'static str {
    "Usage: moss-ledger [--file PATH] COMMAND\n\
Commands:\n\
  init\n\
  record-build PACKAGE --system NAME [--version VERSION] [--configure-flags FLAGS] [--target TRIPLE] [--artifact PATH ...]\n\
  vendor-check DIR [--lockfile Cargo.lock]\n\
  show\n\
Build records capture CFLAGS, CXXFLAGS, LDFLAGS, RUSTFLAGS, rustc version, target, and optional artifact hashes."
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_dir(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "moss-ledger-{}-{nonce}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn hashes_files_with_sha256() {
        let dir = temporary_dir("sha");
        let file = dir.join("sample");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vendor_digest_is_deterministic_and_records_lockfile() {
        let dir = temporary_dir("vendor");
        let vendor = dir.join("vendor");
        fs::create_dir_all(vendor.join("crate-1.0")).unwrap();
        fs::write(vendor.join("crate-1.0/lib.rs"), b"pub fn moss() {}\n").unwrap();
        fs::write(vendor.join("crate-1.0/.cargo-checksum.json"), b"{}\n").unwrap();
        let lock = dir.join("Cargo.lock");
        fs::write(&lock, b"version = 4\n").unwrap();
        let first = vendor_record(&vendor, Some(&lock)).unwrap();
        let second = vendor_record(&vendor, Some(&lock)).unwrap();
        assert_eq!(first["sha256"], second["sha256"]);
        assert_eq!(first["file_count"], 2);
        assert!(first["cargo_lock"]["sha256"].is_string());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn different_file_names_give_different_digests() {
        let digest = |name: &str| {
            let dir = temporary_dir("names");
            fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
            fs::write(dir.join(name), b"same").unwrap();
            let record = vendor_record(&dir, None).unwrap();
            fs::remove_dir_all(dir).unwrap();
            record["sha256"].as_str().unwrap().to_owned()
        };
        assert_ne!(digest("src/lib.rs"), digest("src\\lib.rs"));
        // The digest of ordinary trees must stay what earlier versions recorded.
        let mut expected = Sha256::new();
        expected.update(10u64.to_be_bytes());
        expected.update(b"src/lib.rs");
        expected.update(4u64.to_be_bytes());
        expected.update(b"same");
        assert_eq!(digest("src/lib.rs"), hex(&expected.finalize()));
    }

    #[test]
    fn a_changed_vendor_tree_is_pointed_out() {
        let entry = |path: &str, sha: &str| json!({"path": path, "sha256": sha});
        let mut ledger = empty_ledger();
        assert!(compare_with_last(&ledger, &entry("/v", "a")).starts_with("first"));
        ledger["vendor_states"] = json!([entry("/v", "a"), entry("/v", "b"), entry("/w", "a")]);
        assert!(compare_with_last(&ledger, &entry("/v", "b")).starts_with("unchanged"));
        assert!(compare_with_last(&ledger, &entry("/v", "a")).starts_with("CHANGED"));
    }

    #[test]
    fn ledger_save_and_load_preserve_records() {
        let dir = temporary_dir("json");
        let path = dir.join("ledger.json");
        let mut ledger = empty_ledger();
        ledger["builds"]
            .as_array_mut()
            .unwrap()
            .push(json!({"package":"zlib"}));
        save_ledger(&path, &ledger).unwrap();
        assert_eq!(load_ledger(&path).unwrap(), ledger);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_symlinks_inside_vendor_tree() {
        let dir = temporary_dir("symlink");
        let vendor = dir.join("vendor");
        fs::create_dir_all(&vendor).unwrap();
        let target = dir.join("target");
        fs::write(&target, b"do not follow").unwrap();
        std::os::unix::fs::symlink(&target, vendor.join("crate-link")).unwrap();
        assert!(vendor_record(&vendor, None).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_build_metadata_flags_and_repeated_artifacts() {
        let args = [
            "--system",
            "meson",
            "--version",
            "1.2.3",
            "--configure-flags",
            "-Dtests=false -Dprefix=/usr",
            "--artifact",
            "/usr/lib/libsample.so",
            "--artifact",
            "/usr/bin/sample",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
        let options = parse_build_options(&args).unwrap();
        assert_eq!(options.build_system.as_deref(), Some("meson"));
        assert_eq!(options.version.as_deref(), Some("1.2.3"));
        assert_eq!(options.artifacts.len(), 2);
    }
}
