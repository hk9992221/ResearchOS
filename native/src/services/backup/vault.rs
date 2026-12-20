//! Reader and writer for the desktop v1 authenticated object layout.
//! The ready marker is written last, after reading back the index.
use super::engine::{interrupted, io_error};
use super::*;
use crate::contracts::CancellationToken;
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;
const CHUNK: usize = 8 * 1024 * 1024;
const MAX_INDEX: usize = 32 * 1024 * 1024;
const MAX_SIZE: u64 = 1 << 42;
fn invalid() -> AppError {
    backup_error("Backup verification failed")
}
fn hex(raw: &[u8]) -> String {
    raw.iter().map(|x| format!("{x:02x}")).collect()
}
fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Index {
    format: u32,
    id: String,
    workspace: String,
    app_version: String,
    created: String,
    global: i64,
    project: i64,
    excluded: Vec<String>,
    entries: Vec<Entry>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    size: u64,
    sha: String,
    chunks: Vec<String>,
}
impl Index {
    fn point(&self) -> Result<Value, AppError> {
        if self.format != 1
            || uuid::Uuid::parse_str(&self.id).is_err()
            || !digest(&self.workspace)
            || !(2..=250000).contains(&self.entries.len())
            || self.app_version.len() > 128
            || self.global < 0
            || self.project < 0
            || crate::storage::clock::parse_timestamp(&self.created).is_none()
        {
            return Err(invalid());
        }
        let mut paths = HashSet::new();
        let mut size = 0u64;
        for e in &self.entries {
            managed(&e.name)?;
            size = size.checked_add(e.size).ok_or_else(invalid)?;
            if !paths.insert(e.name.nfc().collect::<String>().to_lowercase())
                || size > MAX_SIZE
                || !digest(&e.sha)
                || e.chunks.len() as u64 != e.size.div_ceil(CHUNK as u64)
                || !e.chunks.iter().all(|d| digest(d))
            {
                return Err(invalid());
            }
        }
        if !paths.contains("global.db") || !paths.contains(".researchos") {
            return Err(invalid());
        }
        Ok(
            json!({"id":self.id,"workspace":self.workspace,"created":self.created,"appVersion":self.app_version,"bytes":size,"files":self.entries.len(),"compatible":self.global<=TARGET_GLOBAL&&self.project<=TARGET_PROJECT}),
        )
    }
}
pub(super) struct Vault {
    key: aead::LessSafeKey,
    mac: hmac::Key,
    prefix: String,
    token: CancellationToken,
    store: Arc<dyn ObjectStore>,
    remote: Remote,
}
impl Vault {
    pub(super) fn new(
        store: Arc<dyn ObjectStore>,
        remote: Remote,
        payload: &Map<String, Value>,
        token: CancellationToken,
    ) -> Result<Self, AppError> {
        remote.validate_s3()?;
        let recovery = payload
            .get("recovery")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?
            .trim();
        if recovery.len() != 64 || !recovery.is_ascii() {
            return Err(invalid());
        }
        let bytes = (0..32)
            .map(|i| u8::from_str_radix(&recovery[i * 2..i * 2 + 2], 16).map_err(|_| invalid()))
            .collect::<Result<Vec<_>, _>>()?;
        let root = hmac::Key::new(hmac::HMAC_SHA256, &bytes);
        let derive = |label: &str| hmac::sign(&root, format!("ResearchOS/v1/{label}").as_bytes());
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, derive("encryption").as_ref())
            .map_err(|_| invalid())?;
        Ok(Self {
            key: aead::LessSafeKey::new(key),
            mac: hmac::Key::new(hmac::HMAC_SHA256, derive("object-ids").as_ref()),
            prefix: format!("v1/{}/", hex(derive("vault").as_ref())),
            store,
            remote,
            token,
        })
    }
    fn keyed(&self, data: &[u8]) -> String {
        hex(hmac::sign(&self.mac, data).as_ref())
    }
    fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>, AppError> {
        self.token.check()?;
        let mut blob = self.store.get(
            &self.remote,
            &format!("{}{name}", self.prefix),
            limit + 28,
            &self.token,
        )?;
        if !(28..=limit + 28).contains(&blob.len()) {
            return Err(invalid());
        }
        let iv = aead::Nonce::try_assume_unique_for_key(&blob[..12]).map_err(|_| invalid())?;
        let data = self
            .key
            .open_in_place(iv, aead::Aad::from(name.as_bytes()), &mut blob[12..])
            .map_err(|_| invalid())?;
        Ok(data.to_vec())
    }
    fn publish(&self, name: &str, data: &[u8]) -> Result<(), AppError> {
        self.token.check()?;
        let mut iv = [0u8; 12];
        SystemRandom::new().fill(&mut iv).map_err(|_| invalid())?;
        let mut bytes = data.to_vec();
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(iv),
                aead::Aad::from(name.as_bytes()),
                &mut bytes,
            )
            .map_err(|_| invalid())?;
        let encrypted = [iv.as_slice(), bytes.as_slice()].concat();
        if !self.store.put(
            &self.remote,
            &format!("{}{name}", self.prefix),
            &encrypted,
            &self.token,
        )? && self.read(name, data.len())? != data
        {
            return Err(invalid());
        }
        Ok(())
    }
    fn index(&self, id: &str) -> Result<Index, AppError> {
        if id.len() != 36 || uuid::Uuid::parse_str(id).is_err() {
            return Err(invalid());
        }
        let marker = self.read(&format!("ready/{id}"), 64)?;
        let data = self.read(&format!("index/{id}"), MAX_INDEX)?;
        if marker != sha256::hex_digest(&data).as_bytes() {
            return Err(invalid());
        }
        let index: Index = serde_json::from_slice(&data).map_err(|_| invalid())?;
        if index.id != id {
            return Err(invalid());
        }
        Ok(index)
    }
    pub(super) fn list(&self, ctx: &RequestContext) -> Result<Value, AppError> {
        let prefix = format!("{}ready/", self.prefix);
        let keys = self.store.keys(&self.remote, &prefix, &self.token)?;
        let mut points = vec![];
        let mut rejected = false;
        for key in keys {
            self.token.check()?;
            ctx.check_cancelled()?;
            let Some(id) = key.strip_prefix(&prefix) else {
                continue;
            };
            match self.index(id).and_then(|i| i.point()) {
                Ok(point) => points.push(point),
                Err(_) => {
                    self.token.check()?;
                    rejected = true
                }
            }
        }
        if points.is_empty() && rejected {
            return Err(backup_error("No verified restore point"));
        }
        points.sort_by(|a, b| b["created"].as_str().cmp(&a["created"].as_str()));
        Ok(json!(points))
    }
    pub(super) fn capture(
        &self,
        core: &BackupCore,
        ctx: &JobRunContext,
    ) -> Result<Value, AppError> {
        let (id, root, _) = core.workspace()?;
        let check = || {
            ctx.check()?;
            self.token.check()?;
            core.session
                .ensure_generation(&id)
                .map_err(|_| interrupted())
        };
        let tmp = tempfile::tempdir().map_err(io_error)?;
        let summary = core.save(ctx, tmp.path(), "")?;
        check()?;
        let dir = tmp.path().join(summary["id"].as_str().ok_or_else(invalid)?);
        let m = read_manifest(&dir.join("manifest.json"))?;
        let marker = fs::read(dir.join("files").join(".researchos")).map_err(io_error)?;
        let mut index = Index {
            format: 1,
            id: uuid::Uuid::new_v4().to_string(),
            created: m.created,
            app_version: m.app_version,
            global: TARGET_GLOBAL,
            project: TARGET_PROJECT,
            workspace: self.keyed(
                format!(
                    "workspace/{}/{}",
                    root.to_string_lossy(),
                    sha256::hex_digest(&marker)
                )
                .as_bytes(),
            ),
            excluded: m.excluded,
            entries: vec![],
        };
        let files = m
            .databases
            .into_iter()
            .map(|x| (x.logical, x.entry, x.bytes, x.sha256))
            .chain(
                m.entries
                    .into_iter()
                    .map(|x| (x.logical, x.entry, x.bytes, x.sha256)),
            );
        let mut seen = HashSet::new();
        let mut done = 0u64;
        core.set_total(m.bytes);
        for (name, path, size, sha) in files {
            check()?;
            managed(&name)?;
            let mut file = fs::File::open(dir.join(path)).map_err(io_error)?;
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            let mut chunks = vec![];
            let mut left = size;
            while left != 0 {
                check()?;
                let mut data = vec![0u8; left.min(CHUNK as u64) as usize];
                file.read_exact(&mut data).map_err(io_error)?;
                hash.update(&data);
                let key = self.keyed(&data);
                if seen.insert(key.clone()) {
                    self.publish(&format!("chunks/{key}"), &data)?
                }
                chunks.push(key);
                left -= data.len() as u64;
                done += data.len() as u64;
                core.add_done(data.len() as u64);
                ctx.stage(
                    "加密并上传备份",
                    50. + 45. * (done as f32 / m.bytes.max(1) as f32),
                )?;
            }
            if hex(hash.finish().as_ref()) != sha {
                return Err(invalid());
            }
            index.entries.push(Entry {
                name,
                size,
                sha,
                chunks,
            });
        }
        let point = index.point()?;
        let data = serde_json::to_vec(&index).map_err(|_| invalid())?;
        if data.len() > MAX_INDEX {
            return Err(invalid());
        }
        let key = format!("index/{}", index.id);
        check()?;
        self.publish(&key, &data)?;
        if self.read(&key, MAX_INDEX)? != data {
            return Err(invalid());
        }
        check()?;
        self.publish(
            &format!("ready/{}", index.id),
            sha256::hex_digest(&data).as_bytes(),
        )?;
        Ok(point)
    }
    pub(super) fn restore(
        &self,
        core: &BackupCore,
        ctx: &RequestContext,
        id: &str,
        target: &Path,
    ) -> Result<Value, AppError> {
        let separate = || backup_error("Choose a separate empty directory");
        if !target.is_absolute()
            || !target.is_dir()
            || fs::read_dir(target).map_err(io_error)?.next().is_some()
        {
            return Err(separate());
        }
        let base = target
            .ancestors()
            .filter(|p| p.is_absolute())
            .last()
            .ok_or_else(separate)?;
        storage::workspace::ensure_inside(base, target).map_err(|_| separate())?;
        let real = target.canonicalize().map_err(io_error)?;
        if let Some(active) = core.session.root() {
            let active = active.canonicalize().map_err(io_error)?;
            if real.starts_with(&active) || active.starts_with(&real) {
                return Err(separate());
            }
        }
        let index = self.index(id)?;
        let point = index.point()?;
        if point["compatible"] != true {
            return Err(backup_error("Newer application required"));
        }
        let bytes = point["bytes"].as_u64().ok_or_else(invalid)?;
        core.check_space(target, bytes)?;
        core.set_total(bytes);
        let tmp = tempfile::Builder::new()
            .prefix(".restoring-")
            .tempdir_in(target)
            .map_err(io_error)?;
        let root = target.join(format!("ResearchOS-{id}"));
        let check = || {
            self.token.check()?;
            ctx.check_cancelled()?;
            if core.session.current().as_ref() != ctx.workspace() {
                return Err(interrupted());
            }
            Ok(())
        };
        let mut dbs = vec![];
        for entry in index.entries {
            check()?;
            let path = tmp.path().join(&entry.name);
            storage::workspace::ensure_inside(tmp.path(), &path).map_err(|_| invalid())?;
            fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(io_error)?;
            let mut f = fs::File::create_new(&path).map_err(io_error)?;
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            let mut left = entry.size;
            for key in &entry.chunks {
                check()?;
                let data = self.read(&format!("chunks/{key}"), CHUNK)?;
                if self.keyed(&data) != *key || data.len() as u64 != left.min(CHUNK as u64) {
                    return Err(invalid());
                }
                digest.update(&data);
                f.write_all(&data).map_err(io_error)?;
                left -= data.len() as u64;
                core.add_done(data.len() as u64);
            }
            f.sync_all().map_err(io_error)?;
            drop(f);
            if left != 0 || hex(digest.finish().as_ref()) != entry.sha {
                return Err(invalid());
            }
            let kind = if entry.name == "global.db" {
                DatabaseKind::Global
            } else if entry.name.starts_with("projects/")
                && entry.name.split('/').count() == 3
                && entry.name.ends_with("/project.db")
            {
                for child in ["notes", "attachments"] {
                    fs::create_dir_all(path.with_file_name(child)).map_err(io_error)?
                }
                DatabaseKind::Project
            } else {
                continue;
            };
            verify_database(&path, kind)?;
            sanitize_copy(&path, kind)?;
            dbs.push(DatabaseEntry {
                logical: entry.name.clone(),
                entry: entry.name,
                kind: kind.to_string(),
                version: if kind == DatabaseKind::Global {
                    index.global
                } else {
                    index.project
                },
                sha256: entry.sha,
                bytes: entry.size,
            });
        }
        for relative in ["library/papers", "projects"] {
            fs::create_dir_all(tmp.path().join(relative)).map_err(io_error)?
        }
        verify_workspace(tmp.path(), &dbs, &|d| tmp.path().join(&d.logical))?;
        check()?;
        if root.exists() || fs::read_dir(target).map_err(io_error)?.count() != 1 {
            return Err(separate());
        }
        fs::rename(tmp.path(), &root).map_err(io_error)?;
        Ok(json!({"root":root}))
    }
}
