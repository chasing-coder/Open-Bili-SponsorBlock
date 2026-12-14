use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use toml_edit::{DocumentMut, Table};

pub const DEFAULT_FILE: &str = "obsb.toml";
pub const SECRET_ENV: [&str; 3] = [
    "SB_ADMIN_TOTP_KEYS",
    "SB_GITHUB_CLIENT_SECRET",
    "SB_GOOGLE_CLIENT_SECRET",
];
const EXAMPLE: &str = include_str!("../../examples/obsb.example.toml");

#[derive(Clone)]
pub struct ConfigFile(PathBuf);

impl ConfigFile {
    pub fn new(path: &Path) -> io::Result<Self> {
        Ok(Self(std::path::absolute(path)?))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn load(&self) -> io::Result<FileOptions> {
        Ok(self.read()?.1)
    }

    fn read(&self) -> io::Result<(DocumentMut, FileOptions)> {
        let text = match fs::read_to_string(&self.0) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => EXAMPLE.to_owned(),
            Err(error) => return Err(error),
        };
        let document = text
            .parse::<DocumentMut>()
            .map_err(|error| invalid_toml(&text, error.span()))?;
        let options = toml_edit::de::from_document(document.clone())
            .map_err(|error| invalid_toml(&text, error.span()))?;
        Ok((document, options))
    }

    pub fn edit<T>(
        &self,
        update: impl FnOnce(&mut DocumentMut, FileOptions) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut lock_path = self.0.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        lock.lock()?;
        let (mut document, options) = self.read()?;
        let result = update(&mut document, options)?;
        let dir = self.0.parent().expect("absolute configuration file path");
        let mut output = NamedTempFile::new_in(dir)?;
        output.write_all(document.to_string().as_bytes())?;
        output.as_file().sync_all()?;
        output.persist(&self.0).map_err(|error| error.error)?;
        Ok(result)
    }

    pub fn relative(&self, path: &Path) -> PathBuf {
        self.0
            .parent()
            .expect("absolute configuration file path")
            .join(path)
    }
}

fn invalid_toml(text: &str, span: Option<std::ops::Range<usize>>) -> io::Error {
    let line = span.map(|span| {
        1 + text
            .bytes()
            .take(span.start)
            .filter(|b| *b == b'\n')
            .count()
    });
    let message = line.map_or_else(
        || "invalid service TOML settings".to_owned(),
        |line| format!("invalid service TOML settings at line {line}"),
    );
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn table(value: &impl Serialize) -> io::Result<Table> {
    toml_edit::ser::to_document(value)
        .map(DocumentMut::into_table)
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "could not serialize local settings",
            )
        })
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileOptions {
    pub listen: Option<SocketAddr>,
    pub database: Option<PathBuf>,
    pub training_feedback_database: Option<PathBuf>,
    pub cache_mib: Option<usize>,
    pub trusted_proxy_ip: Option<IpAddr>,
    pub analysis: AnalysisOptions,
    pub admin: Option<AdminOptions>,
    pub oauth: Option<OAuthOptions>,
}

impl FileOptions {
    pub fn database_path(&self, file: &ConfigFile) -> PathBuf {
        self.database
            .as_deref()
            .map(|path| file.relative(path))
            .or_else(|| env::var_os("SB_DB_PATH").map(PathBuf::from))
            .unwrap_or_else(|| file.relative(Path::new("sponsorblock.sqlite3")))
    }

    pub fn training_feedback_path(&self, file: &ConfigFile) -> PathBuf {
        file.relative(
            self.training_feedback_database
                .as_deref()
                .unwrap_or(Path::new("training-feedback.sqlite3")),
        )
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnalysisOptions {
    pub python: Option<PathBuf>,
    pub model_dir: Option<PathBuf>,
    pub subtitle_dir: Option<PathBuf>,
    parallelism: Option<usize>,
    asr_device: Option<String>,
    asr_model: Option<String>,
    asr_cache_dir: Option<PathBuf>,
    bigru_device: Option<String>,
    cuda_dll_dirs: Option<Vec<PathBuf>>,
}

impl AnalysisOptions {
    pub fn parallelism(&self) -> io::Result<usize> {
        let limit = self.parallelism.unwrap_or(3);
        if !(1..=3).contains(&limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "analysis.parallelism must be between 1 and 3",
            ));
        }
        Ok(limit)
    }

    // The Python worker also runs standalone with the existing environment contract.
    pub fn worker_options(&self, file: &ConfigFile) -> io::Result<Vec<(&'static str, OsString)>> {
        let mut options: Vec<_> = [
            ("SB_ASR_DEVICE", &self.asr_device),
            ("SB_ASR_MODEL", &self.asr_model),
            ("SB_BIGRU_DEVICE", &self.bigru_device),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.as_ref().map(|value| (key, OsString::from(value))))
        .collect();
        if let Some(path) = &self.asr_cache_dir {
            options.push(("SB_ASR_CACHE_DIR", file.relative(path).into_os_string()));
        }
        if let Some(directories) = &self.cuda_dll_dirs {
            let joined = env::join_paths(directories.iter().map(|path| file.relative(path)))
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid CUDA DLL directory")
                })?;
            options.push(("SB_CUDA_DLL_DIR", joined));
        }
        Ok(options)
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminOptions {
    pub totp: BTreeMap<String, String>,
}

impl AdminOptions {
    pub fn legacy() -> io::Result<Self> {
        let value = match env::var("SB_ADMIN_TOTP_KEYS") {
            Ok(value) => value,
            Err(env::VarError::NotPresent) => return Ok(Self::default()),
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
        };
        let mut totp = BTreeMap::new();
        for entry in value.trim().split_terminator(',') {
            let (name, key) = entry.trim().split_once('=').ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid legacy administrator TOTP settings",
                )
            })?;
            if totp.insert(name.to_owned(), key.to_owned()).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate legacy administrator name",
                ));
            }
        }
        Ok(Self { totp })
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OAuthOptions {
    pub public_url: String,
    pub github: OAuthClient,
    pub google: OAuthClient,
}

impl OAuthOptions {
    pub fn legacy() -> Self {
        Self {
            public_url: env::var("SB_PUBLIC_URL").unwrap_or_default(),
            github: OAuthClient::legacy("SB_GITHUB_CLIENT_ID", "SB_GITHUB_CLIENT_SECRET"),
            google: OAuthClient::legacy("SB_GOOGLE_CLIENT_ID", "SB_GOOGLE_CLIENT_SECRET"),
        }
    }
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OAuthClient {
    pub enabled: bool,
    pub client_id: String,
    pub client_secret: String,
}

impl OAuthClient {
    fn legacy(id: &str, secret: &str) -> Self {
        let id = env::var(id).ok();
        let secret = env::var(secret).ok();
        Self {
            enabled: id.is_some() || secret.is_some(),
            client_id: id.unwrap_or_default(),
            client_secret: secret.unwrap_or_default(),
        }
    }
}
