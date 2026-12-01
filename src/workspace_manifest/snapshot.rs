use super::io::{self, check_skills, parse, read_body};
use super::setup::{self, ManifestFile, SetupSelection};
use super::{WorkspaceManifest, check};
use crate::store::{self, Scope};
use anyhow::{Context, Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use std::fs::{self, Metadata};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;

pub(crate) struct Snapshot {
    file: ManifestFile,
    path: Utf8PathBuf,
    body: String,
    metadata: Metadata,
    pub(crate) manifest: WorkspaceManifest,
}

impl Snapshot {
    pub(crate) fn load(
        root: &Utf8Path,
        selection: Option<&SetupSelection>,
    ) -> Result<Option<Self>> {
        let file = setup::active(root, selection)?;
        let Some(body) = read_body(&file)? else {
            return Ok(None);
        };
        let path = publication_path(file.path())?;
        let metadata = fs::symlink_metadata(&path).with_context(|| format!("inspect {path}"))?;
        let manifest = parse(&file, &body)?;
        Ok(Some(Self {
            file,
            path,
            body,
            metadata,
            manifest,
        }))
    }

    pub(crate) fn path(&self) -> &Utf8Path {
        &self.path
    }

    pub(crate) fn save(&self, draft: &WorkspaceManifest) -> Result<bool> {
        check(draft)?;
        let parent = self.path.parent().context("manifest has no parent")?;
        // tempfile 3.27 stages the complete draft before the final comparison and atomic rename.
        // https://docs.rs/tempfile/3.27.0/tempfile/struct.NamedTempFile.html#method.persist
        let mut staged = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("stage {}", self.path))?;
        let body =
            serde_saphyr::to_string(draft).with_context(|| format!("serialize {}", self.path))?;
        staged
            .write_all(body.as_bytes())
            .with_context(|| format!("stage {}", self.path))?;
        let _lock = Scope::Manifest(&self.path).reserve()?;
        let current = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).with_context(|| format!("inspect {}", self.path)),
        };
        if revision(&current) != revision(&self.metadata)
            || publication_path(self.file.path())? != self.path
            || read_body(&self.file)?.as_ref() != Some(&self.body)
        {
            return Ok(false);
        }
        staged
            .persist(&self.path)
            .map_err(|error| error.error)
            .with_context(|| format!("publish {}", self.path))?;
        Ok(true)
    }
}

pub(crate) fn edit(
    root: &Utf8Path,
    selection: Option<&SetupSelection>,
    update: impl FnOnce(&mut WorkspaceManifest) -> bool,
) -> Result<WorkspaceManifest> {
    let file = setup::active(root, selection)?;
    let path = publication_path(file.path())?;
    let _lock = Scope::Manifest(&path).reserve()?;
    ensure!(
        publication_path(file.path())? == path,
        "manifest moved: {}",
        file.path()
    );
    let mut manifest = io::read(&file)?.with_context(|| format!("{path} is gone"))?;
    check(&manifest)?;
    manifest.tiers.dedup()?;
    check_skills(&manifest, root, &path)?;
    if update(&mut manifest) {
        check(&manifest)?;
        store::write_yaml(&path, &manifest)?;
    }
    Ok(manifest)
}

fn publication_path(path: &Utf8Path) -> Result<Utf8PathBuf> {
    // Atomic publication replaces the directory entry, including when the entry is a symlink.
    let parent = path.parent().context("manifest has no parent")?;
    let name = path.file_name().context("manifest has no name")?;
    Ok(parent
        .canonicalize_utf8()
        .with_context(|| format!("resolve manifest {path}"))?
        .join(name))
}

fn revision(metadata: &Metadata) -> (u64, u64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.mtime(),
        metadata.mtime_nsec(),
    )
}
