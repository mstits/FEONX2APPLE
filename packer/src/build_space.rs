//! Mac build destinations and private scratch space. One invocation handles
//! a whole set of paths, or the life cycle of one driver-owned WORK folder.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};

const PREFIX: &str = "nxnative-work-";

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Request {
    Folders {
        work: Option<PathBuf>,
        root: Option<PathBuf>,
        out: Option<String>,
        input: Option<PathBuf>,
        gid: Option<String>,
        #[serde(default)]
        sibling: bool,
    },
    Cleanable {
        work: PathBuf,
        protected: bool,
        inputs: Vec<PathBuf>,
    },
    Scratch {
        fs: String,
        system_fs: String,
        available: f64,
        required: u32,
    },
    Acquire {
        root: PathBuf,
        gid: String,
    },
    Sweep {
        root: PathBuf,
    },
    Release {
        root: PathBuf,
        name: String,
        identity: [u64; 2],
    },
}

fn check_id(gid: &str) -> Result<()> {
    ensure!(
        !gid.is_empty() && gid != "." && gid != ".." && !gid.contains(['/', '\0']),
        "Invalid build identifier"
    );
    Ok(())
}

fn require_directory(path: &Path, option: &str) -> Result<()> {
    ensure!(
        path.is_dir(),
        "no such folder ({option}): {} (is its drive connected?)",
        path.display()
    );
    Ok(())
}

fn folders(
    work: Option<PathBuf>,
    mut root: Option<PathBuf>,
    out: Option<String>,
    input: Option<PathBuf>,
    gid: Option<String>,
    sibling: bool,
) -> Result<Value> {
    if work.is_some() {
        root = None;
    } else if let Some(root) = &root {
        require_directory(root, "--build-root / BUILD_ROOT")?;
    }
    let mut file = None;
    let mut folder = None;
    if let Some(out) = out {
        let path = Path::new(&out);
        let app = path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("app"));
        if !app && (out.ends_with('/') || path.is_dir()) {
            require_directory(path, "-o / OUT_IPA")?;
            folder = Some(out);
        } else {
            file = Some(out);
        }
    }
    let build = if let Some(gid) = gid {
        check_id(&gid)?;
        let name = format!("{gid}_build");
        Some(match work {
            Some(path) if sibling => path.join("programs").join(name),
            Some(path) => path,
            None => root
                .as_ref()
                .or(input.as_ref())
                .context("Missing build root")?
                .join(name),
        })
    } else {
        None
    };
    Ok(json!([root, file, folder, build]))
}

fn identity(m: &Metadata) -> [u64; 2] {
    [m.dev(), m.ino()]
}

// Treat any unexpected metadata error as a reason to retain the build.
// A broken link still indicates user data. The caller supplies both lexical
// and resolved inputs so an alias cannot hide a nested input or output.
fn cleanable(work: &Path, inputs: &[PathBuf]) -> bool {
    let absent =
        |p: &Path| matches!(p.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound);
    if !absent(&work.join("run")) || !absent(&work.join("xcode/DmIOS.xcodeproj")) {
        return false;
    }
    let Ok(root) = crate::dump::folder(work) else {
        return absent(work) && !inputs.iter().any(|path| path.starts_with(work));
    };
    let Ok(m) = root.metadata() else { return false };
    !inputs.iter().any(|path| {
        path.starts_with(work)
            || path.starts_with(&root)
            || path.ancestors().any(|p| {
                p.metadata()
                    .is_ok_and(|item| identity(&item) == identity(&m))
            })
    })
}

// Anchor scratch operations to an open directory, including while creating
// missing parents. Never follow a link that replaces a component mid-build.
fn enter_dir(path: &Path) -> io::Result<()> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)?;
    // SAFETY: the directory descriptor stays open across fchdir. feo-pack
    // handles only one request and starts no workers in this mode.
    if unsafe { libc::fchdir(dir.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn enter(root: &Path, create: bool) -> Result<PathBuf> {
    // Darwin's own temporary folders use these two system aliases.
    let mut path = std::path::absolute(root)?;
    if path.starts_with("/tmp") || path.starts_with("/var") {
        path = Path::new("/private").join(path.strip_prefix("/")?);
    }
    let mut cursor = path.as_path();
    let mut missing = Vec::new();
    loop {
        match enter_dir(cursor) {
            Ok(()) => break,
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                missing.push(cursor.file_name().context("Invalid WORK folder")?);
                cursor = cursor.parent().context("Missing WORK parent")?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotADirectory => {
                anyhow::bail!("WORK is not a folder: {}", root.display())
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Cannot use WORK scratch folder {}", root.display()));
            }
        }
    }
    for name in missing.into_iter().rev() {
        let child = Path::new(name);
        match fs::create_dir(child) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
        enter_dir(child)?;
    }
    Ok(std::env::current_dir()?)
}

fn parent_pid() -> libc::pid_t {
    // SAFETY: getppid takes no arguments and has no preconditions.
    unsafe { libc::getppid() }
}

fn retire(name: &str, expected: Option<[u64; 2]>) -> Result<()> {
    ensure!(
        name.starts_with(PREFIX) && !name.contains('/'),
        "Invalid scratch name"
    );
    let path = Path::new(name);
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)?;
    let before = dir.metadata()?;
    // SAFETY: geteuid has no preconditions.
    let user = unsafe { libc::geteuid() };
    ensure!(before.uid() == user, "Unowned scratch directory");
    let pid_file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path.join("pid"))?;
    let meta = pid_file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == user && meta.nlink() == 1 && meta.len() <= 32,
        "Invalid scratch marker"
    );
    let mut data = String::new();
    pid_file.take(33).read_to_string(&mut data)?;
    let pid: libc::pid_t = data.trim().parse()?;
    ensure!(data.len() <= 32 && pid > 1, "Invalid scratch owner");
    if let Some(expected) = expected {
        ensure!(
            identity(&before) == expected && pid == parent_pid(),
            "Replaced scratch directory"
        );
    } else {
        // SAFETY: signal zero queries liveness only. Never interpret EPERM
        // or an unknown error as permission to discard another build.
        if unsafe { libc::kill(pid, 0) } == 0
            || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
        {
            return Ok(());
        }
    }
    let now = path.symlink_metadata()?;
    ensure!(
        now.is_dir() && identity(&now) == identity(&before),
        "Changed scratch directory"
    );
    fs::remove_dir_all(path)?;
    Ok(())
}

fn sweep() {
    if let Ok(entries) = fs::read_dir(".") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if let Some(name) = name.to_str().filter(|s| s.starts_with(PREFIX)) {
                let _ = retire(name, None);
            }
        }
    }
}

fn acquire(root: &Path, gid: &str) -> Result<Value> {
    check_id(gid)?;
    let root = enter(root, true)?;
    sweep();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("{PREFIX}{gid}-"))
        .tempdir_in(".")?;
    let name = tmp.path().file_name().context("Missing scratch name")?;
    let mut marker = File::create_new(tmp.path().join("pid"))?;
    writeln!(marker, "{}", parent_pid())?;
    let result = json!([root.join(name), identity(&tmp.path().metadata()?)]);
    let _ = tmp.keep();
    Ok(result)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [payload] = args else {
        anyhow::bail!("Expected build-space request")
    };
    let request = serde_json::from_str(payload.to_str().context("Invalid build-space request")?)?;
    let reply = match request {
        Request::Folders {
            work,
            root,
            out,
            input,
            gid,
            sibling,
        } => folders(work, root, out, input, gid, sibling)?,
        Request::Cleanable {
            work,
            protected,
            inputs,
        } => json!(!protected && cleanable(&work, &inputs)),
        Request::Scratch {
            fs,
            system_fs,
            available,
            required,
        } => {
            let slow = |name: &str| matches!(name, "exfat" | "msdos" | "smbfs" | "nfs");
            json!(if !slow(&fs) {
                "local"
            } else if slow(&system_fs) {
                "slow"
            } else if available < f64::from(required) {
                "full"
            } else {
                "system"
            })
        }
        Request::Acquire { root, gid } => acquire(&root, &gid)?,
        Request::Sweep { root } => {
            if enter(&root, false).is_ok() {
                sweep();
            }
            Value::Null
        }
        Request::Release {
            root,
            name,
            identity,
        } => {
            if enter(&root, false).is_ok() {
                let _ = retire(&name, Some(identity));
            }
            Value::Null
        }
    };
    serde_json::to_writer(io::stdout().lock(), &reply)?;
    Ok(())
}
