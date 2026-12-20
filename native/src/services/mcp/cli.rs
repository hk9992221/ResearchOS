//! Bundled CLI installation. An upgrade only replaces an unmodified copy.
use super::*;
use std::{fs, io, path::Path};
const MARKER: &str = ".researchos-install";
fn fingerprint(root: &Path) -> io::Result<String> {
    fn visit(root: &Path, base: &Path, h: &mut Sha256) -> io::Result<()> {
        let mut entries = fs::read_dir(base)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|f| f.file_name());
        for e in entries {
            let name = e
                .file_name()
                .into_string()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            if root == base && name == MARKER {
                continue;
            }
            let kind = e.file_type()?;
            if kind.is_dir() {
                h.update(format!("dir:{name}\0"));
                visit(root, &e.path(), h)?;
                h.update(b"end\0")
            } else if kind.is_file() {
                h.update(format!("file:{name}\0"));
                h.update(Sha256::digest(fs::read(e.path())?))
            } else {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }
    let mut h = Sha256::new();
    visit(root, root, &mut h)?;
    Ok(h.finalize().iter().map(|v| format!("{v:02x}")).collect())
}
fn directory(path: &Path) -> Result<()> {
    if let Err(e) = fs::create_dir(path) {
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(internal(e));
        }
    }
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(conflict("Skill path is not a local directory"));
    }
    Ok(())
}
pub(super) fn install(target: &str, port: u16) -> Result {
    let name = match target {
        "codex" => ".agents",
        "claude" => ".claude",
        _ => return Err(invalid("Invalid CLI target")),
    };
    let home = if let Some(tmp) = std::env::var_os("RESEARCHOS_ISOLATED_ROOT") {
        let root = std::path::PathBuf::from(tmp);
        if !root.is_absolute() || !root.is_dir() {
            return Err(invalid("Invalid isolated profile"));
        }
        let home = root.join("cli-home");
        directory(&home)?;
        home
    } else {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| internal("Home directory unavailable"))?
    };
    let base = home.join(name);
    directory(&base)?;
    let parent = base.join("skills");
    directory(&parent)?;
    let dest = parent.join("researchos");
    let existing = match fs::symlink_metadata(&dest) {
        Ok(meta) => {
            let stamp = dest.join(MARKER);
            let changed = || conflict("同名 Skill 已存在或已被修改，未覆盖本地文件");
            if !meta.is_dir()
                || !fs::symlink_metadata(&stamp).is_ok_and(|m| m.is_file())
                || fs::read_to_string(stamp).map_err(|_| changed())?
                    != fingerprint(&dest).map_err(|_| changed())?
            {
                return Err(changed());
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(internal(e)),
    };
    let stage = tempfile::Builder::new()
        .prefix(".researchos-stage-")
        .tempdir_in(&parent)
        .map_err(internal)?;
    for dir in ["agents", "references", "scripts"] {
        directory(&stage.path().join(dir))?
    }
    macro_rules! asset {
        ($name:literal) => {
            (
                $name,
                include_bytes!(concat!("../../../../resources/skills/researchos/", $name))
                    .as_slice(),
            )
        };
    }
    macro_rules! cli {
        ($name:literal) => {
            (
                concat!("scripts/", $name),
                include_bytes!(concat!(env!("OUT_DIR"), "/", $name)).as_slice(),
            )
        };
    }
    for (file, bytes) in [
        asset!("SKILL.md"),
        asset!("agents/openai.yaml"),
        asset!("references/backup.md"),
        asset!("references/experiments.md"),
        asset!("references/literature.md"),
        asset!("references/search.md"),
        asset!("references/notes.md"),
        asset!("references/projects.md"),
        asset!("references/weekly.md"),
        asset!("references/writing.md"),
        cli!("researchos.js"),
        cli!("commands.js"),
        cli!("client.js"),
        cli!("writing.js"),
    ] {
        if bytes.is_empty() {
            return Err(AppError::new(
                ErrorCode::ExternalUnavailable,
                "CLI resources missing",
            ));
        }
        fs::write(stage.path().join(file), bytes).map_err(internal)?;
    }
    let scripts = stage.path().join("scripts");
    fs::write(scripts.join("port"), port.to_string()).map_err(internal)?;
    fs::write(scripts.join("package.json"), r#"{"type":"commonjs"}"#).map_err(internal)?;
    #[cfg(windows)]
    fs::write(
        scripts.join("researchos.cmd"),
        "@node \"%~dp0researchos.js\" %*\r\n",
    )
    .map_err(internal)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = scripts.join("researchos");
        fs::write(
            &file,
            "#!/bin/sh\nexec node \"$(dirname \"$0\")/researchos.js\" \"$@\"\n",
        )
        .map_err(internal)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).map_err(internal)?;
    }
    fs::write(
        stage.path().join(MARKER),
        fingerprint(stage.path()).map_err(internal)?,
    )
    .map_err(internal)?;
    let backup = parent.join(format!(".researchos-backup-{}", id()));
    if existing {
        fs::rename(&dest, &backup).map_err(internal)?
    }
    if let Err(e) = fs::rename(stage.path(), &dest) {
        if existing {
            fs::rename(&backup, &dest).map_err(internal)?
        }
        return Err(internal(e));
    }
    let _ = stage.keep();
    if existing {
        fs::remove_dir_all(backup).map_err(internal)?
    }
    Ok(json!({"script":dest.join("scripts/researchos.js")}))
}
