use super::{INVENTORY, Included, MANIFEST, Source};
use crate::util;
use anyhow::{Result, ensure};
use camino::{Utf8Path, Utf8PathBuf};
use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
struct Transfer {
    format_version: u8,
    files: Vec<Included>,
}

#[derive(Debug, clap::Args)]
pub(crate) struct Verify {
    directory: Utf8PathBuf,
    /// Manifest SHA-256 saved separately on the source machine.
    #[arg(long)]
    sha256: String,
}

impl Verify {
    pub(crate) fn run(self) -> Result<()> {
        let root = util::current_dir_utf8()?.join(self.directory);
        let mut source = Source::at(root.clone())?;
        let manifest = source.index(MANIFEST)?;
        ensure!(
            hex::encode(Sha256::digest(&manifest)) == self.sha256,
            "manifest integrity mismatch"
        );
        let transfer: Transfer = serde_json::from_slice(&manifest)?;
        ensure!(transfer.format_version == 1, "unknown export format");
        ensure!(
            transfer.files.iter().any(|file| file.path == INVENTORY),
            "missing inventory"
        );
        for file in &transfer.files {
            ensure!(
                Utf8Path::new(&file.path).is_relative(),
                "absolute payload path"
            );
            let bytes = if file.path == INVENTORY {
                source.index(INVENTORY)?
            } else {
                source.read(&root.join(&file.path))?
            };
            ensure!(
                bytes.len() == file.bytes && hex::encode(Sha256::digest(&bytes)) == file.sha256,
                "integrity mismatch for {}",
                file.path
            );
        }
        source.verify()?;
        println!(
            "Verified manifest and {} listed files",
            transfer.files.len()
        );
        Ok(())
    }
}
