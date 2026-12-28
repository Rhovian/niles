use super::{
    archive::final_pane_path,
    resolve::{latest_archive, live_record},
    validate_id,
};
use crate::commands::Output;
use crate::util;
use anyhow::{Context, Result, bail};
use std::{fs, io::ErrorKind};

pub fn report(id: String, output: &mut Output<'_>) -> Result<()> {
    validate_id(&id)?;
    let (dir, meta, archived) =
        if let Some((dir, meta)) = live_record(&util::current_dir_utf8()?, &id)? {
            (dir, meta, false)
        } else {
            let dir = latest_archive(&id)?.with_context(|| {
                format!("no report found for worker '{id}': no live worker or archive found")
            })?;
            let meta = super::meta::read_record(&dir)?
                .with_context(|| format!("missing archived metadata at {dir}"))?;
            (dir, meta, true)
        };
    let path = dir.join(meta.report_path()?);
    let body = match fs::read_to_string(&path) {
        Ok(body) => body,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let final_pane = final_pane_path(&dir);
            if final_pane.exists() {
                bail!(
                    "no report found for worker '{id}' at {path}; final pane snapshot is available at {final_pane}"
                );
            }
            bail!(
                "no report found for worker '{id}' at {path}; workers should write substantial deliverables to report.md"
            );
        }
        Err(err) => return Err(err).with_context(|| format!("failed to read {path}")),
    };
    if archived {
        writeln!(
            output.err,
            "serving archived report from {path} (archive: {dir})"
        )?;
    }
    write!(output.out, "{body}")?;
    Ok(())
}
