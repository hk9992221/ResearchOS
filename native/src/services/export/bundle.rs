//! Stream each file through a size check, SHA-256 and cancellation guard.
//! Never delegate path selection to an archive's extract implementation.
use super::*;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use unicode_normalization::UnicodeNormalization;
const MAX_FILES: usize = 250_000;
const MAX_BYTES: u64 = 1 << 42;
pub(super) type Check<'a> = &'a dyn Fn() -> Result<()>;
pub(super) struct Contents {
    pub root: PathBuf,
    pub format: &'static str,
    pub files: BTreeMap<String, (u64, String)>,
}
pub(super) fn portable(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 2048 || name.split('/').count() > 128 {
        return Err(invalid("路径为空或过长"));
    }
    for segment in name.split('/') {
        let stem = segment.split('.').next().unwrap_or("").to_ascii_uppercase();
        if segment.is_empty()
            || segment.len() > 255
            || segment.ends_with(['.', ' '])
            || segment.chars().any(|c| {
                c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            })
            || matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit())
        {
            return Err(invalid("非法文件路径"));
        }
    }
    Ok(())
}
pub(super) fn stream(
    mut source: impl Read,
    mut target: impl Write,
    size: u64,
    check: Check,
) -> Result<(u64, String)> {
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        check()?;
        let n = source.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64).ok_or_else(integrity)?;
        if total > size {
            return Err(integrity());
        }
        hasher.update(&buf[..n]);
        target.write_all(&buf[..n]).map_err(io)?;
    }
    if total != size {
        return Err(integrity());
    }
    Ok((
        total,
        hasher
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    ))
}
pub(super) fn copy(source: &Path, target: &Path, check: Check) -> Result<(u64, String)> {
    let original = fs::File::open(source).map_err(io)?;
    let size = original.metadata().map_err(io)?.len();
    fs::create_dir_all(target.parent().ok_or_else(integrity)?).map_err(io)?;
    let file = fs::File::create_new(target).map_err(io)?;
    let result = stream(original, &file, size, check)?;
    file.sync_all().map_err(io)?;
    Ok(result)
}
pub(super) fn walk(
    root: &Path,
    check: Check,
    skip_links: bool,
) -> Result<(Vec<(String, u64)>, Vec<String>)> {
    let mut stack = vec![(String::new(), root.to_owned())];
    let mut files = vec![];
    let mut skipped = vec![];
    let mut visited = 0;
    while let Some((relative, dir)) = stack.pop() {
        check()?;
        for item in fs::read_dir(&dir).map_err(io)? {
            check()?;
            visited += 1;
            if visited > MAX_FILES {
                return Err(invalid("项目包文件数超限"));
            }
            let item = item.map_err(io)?;
            let part = item
                .file_name()
                .into_string()
                .map_err(|_| invalid("路径编码不可用"))?;
            let name = if relative.is_empty() {
                part
            } else {
                format!("{relative}/{part}")
            };
            portable(&name)?;
            let path = item.path();
            if ensure(root, &path).is_err() {
                if skip_links {
                    skipped.push(name);
                    continue;
                }
                return Err(invalid("不支持链接文件"));
            }
            let meta = fs::symlink_metadata(&path).map_err(io)?;
            if meta.is_dir() {
                stack.push((name, path))
            } else if meta.is_file() {
                files.push((name, meta.len()))
            } else {
                return Err(invalid("不支持的文件类型"));
            }
        }
    }
    files.sort();
    Ok((files, skipped))
}
struct Extract<'a> {
    dir: &'a Path,
    check: Check<'a>,
    space: u64,
    seen: HashSet<String>,
    files: BTreeMap<String, (u64, String)>,
}
impl Extract<'_> {
    fn take(&mut self, name: &str, size: u64, source: impl Read) -> Result<()> {
        (self.check)()?;
        portable(name)?;
        if !self
            .seen
            .insert(name.nfc().collect::<String>().to_lowercase())
            || self.seen.len() > MAX_FILES
        {
            return Err(invalid("文件路径重复或数量超限"));
        }
        self.space = self
            .space
            .checked_sub(size)
            .ok_or_else(|| io("项目包空间不足或大小超限"))?;
        let path = self.dir.join(name);
        ensure(self.dir, &path)?;
        fs::create_dir_all(path.parent().ok_or_else(integrity)?).map_err(io)?;
        let file = fs::File::create_new(&path).map_err(io)?;
        let entry = stream(source, file, size, self.check)?;
        self.files.insert(name.to_owned(), entry);
        Ok(())
    }
}
pub(super) fn unpack(source: &Path, dest: &Path, check: Check) -> Result<Contents> {
    absolute(source)?;
    if !source.exists() {
        return Err(not_found("项目包不存在"));
    }
    let mut sink = Extract {
        dir: dest,
        check,
        space: free(dest, 0)?.min(MAX_BYTES),
        seen: HashSet::new(),
        files: BTreeMap::new(),
    };
    let ext = source.to_string_lossy().to_ascii_lowercase();
    let format = if source.is_dir() {
        for (name, bytes) in walk(source, check, false)?.0 {
            let file = source.join(&name);
            ensure(source, &file)?;
            sink.take(&name, bytes, fs::File::open(file).map_err(io)?)?;
        }
        "folder"
    } else if ext.ends_with(".zip") {
        let mut zip =
            zip::ZipArchive::new(fs::File::open(source).map_err(io)?).map_err(|_| integrity())?;
        if zip.len() > MAX_FILES {
            return Err(invalid("文件数量超限"));
        }
        for i in 0..zip.len() {
            check()?;
            let mut file = zip.by_index(i).map_err(|_| integrity())?;
            let name = file.name().to_owned();
            if file.is_dir() {
                portable(name.trim_end_matches('/'))?;
                continue;
            }
            if file
                .unix_mode()
                .is_some_and(|v| !matches!(v & 0o170000, 0 | 0o100000))
            {
                return Err(invalid("不支持非常规归档条目"));
            }
            sink.take(&name, file.size(), &mut file)?;
        }
        "zip"
    } else if ext.ends_with(".tar.gz") || ext.ends_with(".tgz") {
        let mut tar = tar::Archive::new(GzDecoder::new(fs::File::open(source).map_err(io)?));
        for (n, item) in tar.entries().map_err(|_| integrity())?.enumerate() {
            check()?;
            if n >= MAX_FILES {
                return Err(invalid("文件数量超限"));
            }
            let mut item = item.map_err(|_| integrity())?;
            let name = String::from_utf8(item.path_bytes().to_vec()).map_err(|_| integrity())?;
            if item.header().entry_type().is_dir() {
                portable(name.trim_end_matches('/'))?;
                continue;
            }
            if !item.header().entry_type().is_file() {
                return Err(invalid("不支持非常规归档条目"));
            }
            sink.take(&name, item.size(), &mut item)?;
        }
        let mut tail = Vec::new();
        tar.into_inner()
            .take(65_537)
            .read_to_end(&mut tail)
            .map_err(|_| integrity())?;
        if tail.len() > 65_536 || tail.iter().any(|b| *b != 0) {
            return Err(integrity());
        }
        "tar.gz"
    } else {
        return Err(invalid("不支持的项目包格式"));
    };
    let mut prefixes = sink
        .files
        .keys()
        .filter_map(|name| name.strip_suffix("manifest.json"))
        .filter(|s| s.is_empty() || s.ends_with('/') && s.matches('/').count() == 1);
    let prefix = prefixes
        .next()
        .ok_or_else(|| invalid("找不到清单"))?
        .to_owned();
    if prefixes.next().is_some() {
        return Err(invalid("项目包根目录不唯一"));
    }
    let mut files = BTreeMap::new();
    for (name, item) in sink.files {
        let relative = name.strip_prefix(&prefix).ok_or_else(integrity)?;
        files.insert(relative.to_string(), item);
    }
    Ok(Contents {
        root: dest.join(prefix),
        format,
        files,
    })
}
struct Checked<'a> {
    source: fs::File,
    check: Check<'a>,
}
impl Read for Checked<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if (self.check)().is_err() {
            return Err(std::io::Error::other("cancelled"));
        }
        self.source.read(b)
    }
}
pub(super) fn pack(
    dir: &Path,
    base: &str,
    format: &str,
    archive: &Path,
    check: Check,
) -> Result<()> {
    let files = walk(dir, check, false)?.0;
    let file = fs::File::create_new(archive).map_err(io)?;
    if format == "zip" {
        let mut zip = zip::ZipWriter::new(file);
        for (name, size) in files {
            check()?;
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .large_file(size >= u32::MAX as u64);
            zip.start_file(format!("{base}/{name}"), options)
                .map_err(io)?;
            stream(
                fs::File::open(dir.join(name)).map_err(io)?,
                &mut zip,
                size,
                check,
            )?;
        }
        zip.finish().map_err(io)?.sync_all().map_err(io)?;
    } else {
        let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::default()));
        for (name, size) in files {
            check()?;
            let source = fs::File::open(dir.join(&name)).map_err(io)?;
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o600);
            header.set_size(size);
            header.set_cksum();
            if let Err(e) = tar.append_data(
                &mut header,
                format!("{base}/{name}"),
                Checked { source, check },
            ) {
                check()?;
                return Err(io(e));
            }
        }
        tar.into_inner()
            .map_err(io)?
            .finish()
            .map_err(io)?
            .sync_all()
            .map_err(io)?;
    }
    Ok(())
}
