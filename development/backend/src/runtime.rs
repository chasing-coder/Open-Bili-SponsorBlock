use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use crate::{
    analysis::worker,
    settings::{AnalysisOptions, ConfigFile, DEFAULT_FILE},
};

pub struct Paths {
    pub config: ConfigFile,
    pub frontend: PathBuf,
}

impl Paths {
    pub fn discover(explicit: Option<&Path>) -> io::Result<Self> {
        let exe = env::current_exe()?;
        let bin = exe.parent().expect("executable directory");
        let cwd = env::current_dir()?;
        let releases = bin.parent().filter(|p| p.ends_with("releases"));
        let base = if let Some(production) = releases.and_then(Path::parent) {
            production.to_owned()
        } else if cwd.join("development/backend/Cargo.toml").is_file() {
            cwd.join("development")
        } else {
            cwd
        };
        let config = ConfigFile::new(explicit.unwrap_or(&base.join(DEFAULT_FILE)))?;
        let frontend = if releases.is_some() || bin.join("frontend").is_dir() {
            bin.join("frontend")
        } else {
            config.relative(Path::new("frontend"))
        };
        Ok(Self { config, frontend })
    }

    pub fn inference(
        &self,
        options: &AnalysisOptions,
    ) -> io::Result<(OsString, Option<worker::Config>)> {
        let resolve = |path: &Path| self.config.relative(path);
        let model = options
            .model_dir
            .as_deref()
            .map(resolve)
            .or_else(|| env::var_os("SB_MODEL_DIR").map(PathBuf::from));
        let python = options
            .python
            .as_deref()
            .map(|path| {
                if path.components().count() == 1 {
                    path.as_os_str().to_owned()
                } else {
                    resolve(path).into_os_string()
                }
            })
            .or_else(|| env::var_os("SB_PYTHON"))
            .or_else(|| {
                let interpreter = if cfg!(windows) {
                    ".venv/Scripts/python.exe"
                } else {
                    ".venv/bin/python"
                };
                model
                    .as_ref()
                    .map(|dir| dir.join(interpreter))
                    .filter(|path| path.is_file())
                    .map(PathBuf::into_os_string)
            })
            .unwrap_or_else(|| "python".into());

        // Playback, submissions and OAuth remain available without an inference provider.
        let Some(model) = model else {
            return Ok((python, None));
        };
        let script = model.join("analyze.py");
        if !script.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "Configured inference entry point is missing: {}",
                    script.display()
                ),
            ));
        }
        let subtitles = options
            .subtitle_dir
            .as_deref()
            .map(resolve)
            .or_else(|| env::var_os("SB_SUBTITLE_DIR").map(PathBuf::from))
            .unwrap_or_else(|| resolve(Path::new("subtitles")));
        let config = worker::Config {
            python: python.clone(),
            script,
            subtitles,
            options: options.worker_options(&self.config)?,
            parallelism: options.parallelism()?,
        };
        Ok((python, Some(config)))
    }
}
