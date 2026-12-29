use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installation {
    pub directory: PathBuf,
    #[serde(default)]
    pub(super) assets: Option<PathBuf>,
    #[serde(default)]
    pub(super) bin: Option<PathBuf>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    api_version: u32,
    pub id: String,
    pub version: String,
    name: String,
    description: String,
    #[serde(default, skip_serializing)]
    private_directory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minimum_width: Option<u16>,
    inputs: Vec<Input>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    File,
    Files,
    Directory,
    Boolean,
    Command,
    String,
    Secret,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    label: String,
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    extensions: Vec<String>,
}

pub(super) struct Plugin {
    pub manifest: Manifest,
    install: Installation,
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Plugin {
    pub fn load(install: Installation) -> anyhow::Result<Self> {
        let dir = &install.directory;
        anyhow::ensure!(
            dir.is_absolute() && dir.join("launch.py").is_file(),
            "Invalid plugin {}",
            dir.display()
        );
        for path in [&install.assets, &install.bin].into_iter().flatten() {
            anyhow::ensure!(
                path.is_absolute() && path.is_dir(),
                "Invalid plugin path {}",
                path.display()
            );
        }
        let manifest: Manifest = serde_json::from_slice(&std::fs::read(dir.join("plugin.json"))?)?;
        let mut keys = BTreeSet::new();
        anyhow::ensure!(
            manifest.api_version == 1
                && manifest
                    .minimum_width
                    .is_none_or(|w| (320..=2560).contains(&w))
                && manifest
                    .private_directory
                    .as_ref()
                    .is_none_or(|d| valid_id(d) && d != "." && d != "..")
                && valid_id(&manifest.id)
                && manifest.inputs.iter().all(|field| valid_id(&field.id)
                    && keys.insert(&field.id)
                    && (field.kind != Kind::Secret || field.default.is_null())),
            "Invalid preview manifest in {}",
            dir.display()
        );
        Ok(Self { manifest, install })
    }

    pub fn inputs(&self, root: &Path, mut supplied: BTreeMap<String, Value>) -> FedResult<Value> {
        let mut result = serde_json::Map::new();
        for field in &self.manifest.inputs {
            let value = supplied
                .remove(&field.id)
                .unwrap_or_else(|| field.default.clone());
            let invalid = || FedError::BadRequest(format!("Invalid input: {}", field.label));
            if field.optional && (value.is_null() || value == "") {
                continue;
            }
            let valid_file = |v: &Value| {
                v.as_str().is_some_and(|s| {
                    (field.extensions.is_empty()
                        || field
                            .extensions
                            .iter()
                            .any(|ext| s.to_ascii_lowercase().ends_with(ext)))
                        && super::super::workspace_fs::open_contained_file_in_root_read(root, s)
                            .is_ok()
                })
            };
            let valid = match field.kind {
                Kind::File => valid_file(&value),
                Kind::Files => value.as_array().is_some_and(|files| {
                    (field.optional || !files.is_empty())
                        && files.len() <= 128
                        && files.iter().all(valid_file)
                }),
                Kind::Directory => value.as_str().is_some_and(|s| {
                    !s.is_empty()
                        && Path::new(s).components().all(|c| {
                            matches!(
                                c,
                                std::path::Component::Normal(_) | std::path::Component::CurDir
                            )
                        })
                        && root
                            .join(s)
                            .canonicalize()
                            .is_ok_and(|p| p.starts_with(root) && p.is_dir())
                }),
                Kind::Boolean => value.is_boolean(),
                _ => value
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty() && !s.contains('\0')),
            };
            if !valid {
                return Err(invalid());
            }
            result.insert(field.id.clone(), value);
        }
        if !supplied.is_empty() {
            return Err(FedError::BadRequest("Unknown preview inputs".into()));
        }
        Ok(Value::Object(result))
    }

    pub fn spawn(&self, root: &Path, origin: &str, inputs: Value) -> anyhow::Result<Process> {
        use std::os::fd::OwnedFd;
        let directory = tempfile::tempdir()?;
        let socket = directory.path().join("app.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let mut cmd = Command::new("bwrap");
        // An empty root, isolated loopback, and no inherited server credentials.
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .args([
                "--die-with-parent",
                "--new-session",
                "--unshare-all",
                "--proc",
                "/proc",
                "--dev",
                "/dev",
                "--tmpfs",
                "/tmp",
                "--dir",
                "/tmp/home",
            ]);
        for system in ["/usr", "/nix/store", "/lib", "/lib64", "/bin"] {
            if Path::new(system).is_dir() {
                cmd.args(["--ro-bind", system, system]);
            }
        }
        if let Some(path) = &self.install.assets {
            cmd.arg("--ro-bind").arg(path).arg("/assets");
        }
        // Keep Nix packages at their store paths so relative symlinks (npm)
        // and wrapped executables can find the rest of their closure.
        let tools = match &self.install.bin {
            Some(dir) if dir.starts_with("/nix/store") => dir.to_string_lossy().into_owned(),
            Some(dir) => {
                cmd.arg("--ro-bind").arg(dir).arg("/tools");
                "/tools".into()
            }
            None => String::new(),
        };
        let path = std::env::var("PATH")?
            .split(':')
            .filter(|p| p.starts_with("/nix/store/"))
            .collect::<Vec<_>>()
            .join(":");
        let path = [tools.as_str(), path.as_str(), "/usr/bin", "/bin"]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(":");
        cmd.arg("--ro-bind")
            .arg(&self.install.directory)
            .arg("/plugin")
            .arg("--bind")
            .arg(root)
            .arg("/workspace");
        if let Some(dir) = &self.manifest.private_directory {
            cmd.arg("--tmpfs").arg(format!("/workspace/{dir}"));
        }
        cmd.args([
            "--chdir",
            "/workspace",
            "--setenv",
            "HOME",
            "/tmp/home",
            "--setenv",
            "PATH",
            &path,
            "--",
            "python3",
            "-I",
            "-c",
            include_str!("runner.py"),
        ])
        .env(
            "CHOBITS_LAUNCH",
            serde_json::to_string(&json!({"origin":origin,"inputs":inputs}))?,
        )
        .stdin(Stdio::from(OwnedFd::from(listener)))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
        Ok(Process {
            child: cmd.spawn()?,
            socket,
            _directory: directory,
        })
    }
}

pub(super) struct Process {
    pub child: tokio::process::Child,
    pub socket: PathBuf,
    _directory: tempfile::TempDir,
}

impl Process {
    pub async fn ready(&mut self) -> anyhow::Result<String> {
        let mut line = String::new();
        BufReader::new(self.child.stdout.take().unwrap().take(4096))
            .read_line(&mut line)
            .await?;
        let fragment: String = serde_json::from_str(&line)?;
        anyhow::ensure!(
            fragment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"=-_.".contains(&b))
        );
        Ok(fragment)
    }
}
