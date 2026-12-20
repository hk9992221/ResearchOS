//! Personal-library reader. Only Zotero's SQLite file uses the internal id 1.
use super::common::*;
use rusqlite::OpenFlags;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn personal(id: &str) -> Result<()> {
    if !matches!(id.trim(), "0" | "1" | "") {
        return Err(invalid("仅支持 Zotero 个人库", "libraryId"));
    }
    Ok(())
}
pub(super) fn key(s: &str) -> Result<&str> {
    if s.is_empty()
        || s.len() > 128
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(invalid("无效的 Zotero 键", "key"));
    }
    Ok(s)
}

pub(super) struct Reader {
    base: String,
    api: bool,
    dir: Option<PathBuf>,
    conn: Option<Connection>,
    error: Option<String>,
    profile: Option<PathBuf>,
    linked: Option<PathBuf>,
}
pub(super) struct Attachment {
    pub key: String,
    pub path: Option<PathBuf>,
    pub view: Value,
}
fn get(base: &str, route: &str, timeout: u64) -> Result<(Value, Option<usize>)> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(timeout)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build(),
    );
    let mut response = agent
        .get(format!("{base}/{route}"))
        .header("Accept", "application/json")
        .call()
        .map_err(|e| external(format!("Zotero 本地 API 不可用：{e}")))?;
    match response.status().as_u16() {
        200 => (),
        404 => return Err(absent("Zotero 条目不存在")),
        403 => return Err(external("请在 Zotero 设置中允许本地 API 通信")),
        code => return Err(external(format!("Zotero 本地 API 返回 HTTP {code}"))),
    }
    let total = response
        .headers()
        .get("Total-Results")
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let bytes = response
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_vec()
        .map_err(external)?;
    Ok((serde_json::from_slice(&bytes).map_err(external)?, total))
}
fn api_all(base: &str, route: &str) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for _ in 0..1000 {
        let (body, total) = get(
            base,
            &format!("{route}?start={}&limit=100", result.len()),
            3,
        )?;
        let page = body
            .as_array()
            .ok_or_else(|| external("Zotero 列表格式错误"))?;
        result.extend_from_slice(page);
        if page.len() < 100 || total.is_some_and(|n| result.len() >= n) {
            return Ok(result);
        }
    }
    Err(AppError::new(ErrorCode::LimitExceeded, "Zotero 页数过多"))
}
fn profile_config() -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let folder = if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Zotero/Zotero"))
    } else {
        home.as_ref().map(|h| {
            h.join(if cfg!(target_os = "macos") {
                "Library/Application Support/Zotero"
            } else {
                ".zotero/zotero"
            })
        })
    };
    let profile = folder.and_then(|f| {
        let raw = std::fs::read_to_string(f.join("profiles.ini")).ok()?;
        let mut list = raw
            .split('[')
            .filter(|s| s.starts_with("Profile"))
            .collect::<Vec<_>>();
        list.sort_by_key(|s| !s.contains("Default=1"));
        let path = list
            .first()?
            .lines()
            .find_map(|s| s.strip_prefix("Path="))?;
        Some(f.join(path.trim()))
    });
    let prefs = profile
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p.join("prefs.js")).ok())
        .unwrap_or_default();
    let pref = |name: &str| {
        prefs.lines().find_map(|s| {
            s.trim()
                .strip_prefix(&format!("user_pref(\"extensions.zotero.{name}\", "))
                .and_then(|s| s.strip_suffix(");"))
                .and_then(|v| serde_json::from_str::<String>(v).ok())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
    };
    (
        profile,
        pref("dataDir").or_else(|| home.map(|p| p.join("Zotero"))),
        pref("baseAttachmentPath"),
    )
}
impl Reader {
    pub fn open(h: &LibraryHandlers) -> Result<Self> {
        let configured = h
            .preferences
            .as_ref()
            .map(|s| s.get_config())
            .transpose()?
            .and_then(|c| c.zotero_data_dir)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let (profile, dir, linked) = if h.preferences.is_some() && h.zotero_port == 23119 {
            let (profile, auto, linked) = profile_config();
            (profile, configured.or(auto), linked)
        } else {
            (None, configured, None)
        };
        let base = format!("http://127.0.0.1:{}/api/users/0", h.zotero_port);
        let probe = if h.zotero_port == 0 || h.preferences.is_none() {
            Err(external("未启用 Zotero 本地 API"))
        } else {
            get(&base, "collections?limit=1", 1)
        };
        let mut error = probe.err().map(|e| e.message().to_string());
        let api = error.is_none();
        let conn = dir
            .as_ref()
            .map(|dir| dir.join("zotero.sqlite"))
            .filter(|p| p.is_file())
            .and_then(|file| {
                let opened = Connection::open_with_flags(
                    file,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .and_then(|c| {
                    c.busy_timeout(Duration::from_secs(3))?;
                    c.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
                    c.prepare("SELECT itemID,libraryID FROM items LIMIT 1")?;
                    Ok(c)
                });
                opened
                    .map_err(|e| error = Some(format!("无法只读打开 Zotero：{e}")))
                    .ok()
            });
        Ok(Self {
            base,
            api,
            dir,
            conn,
            error,
            profile,
            linked,
        })
    }
    pub fn mode(&self) -> &'static str {
        if self.api {
            "local_api"
        } else if self.conn.is_some() {
            "sqlite"
        } else {
            "unavailable"
        }
    }
    pub fn require(&self) -> Result<()> {
        if !self.api && self.conn.is_none() {
            return Err(external(
                self.error.as_deref().unwrap_or("未找到 Zotero 数据目录"),
            ));
        }
        Ok(())
    }
    fn fallback<T>(
        &self,
        api: impl FnOnce(&str) -> Result<T>,
        sqlite: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        if self.api {
            match api(&self.base) {
                Err(e) if self.conn.is_some() && e.code() == ErrorCode::ExternalUnavailable => {}
                other => return other,
            }
        }
        self.require()?;
        sqlite(
            self.conn
                .as_ref()
                .ok_or_else(|| external("Zotero 不可用"))?,
        )
    }
    pub fn collections(&self) -> Result<Vec<Value>> {
        self.fallback(|base|api_all(base,"collections")?.into_iter().map(|v|{
            let d=&v["data"];
            let key=key(v["key"].as_str().unwrap_or(text(d,"key")))?;
            Ok(json!({"libraryId":"0","key":key,"name":text(d,"name"),"parentKey":d["parentCollection"].as_str().filter(|s|!s.is_empty()),"itemCount":v["meta"]["numItems"].as_i64().unwrap_or(0)}))
        }).collect(),|c|rows(c,"SELECT c.key,c.collectionName,p.key,(SELECT count(*) FROM collectionItems ci JOIN items i ON i.itemID=ci.itemID JOIN itemTypes t ON t.itemTypeID=i.itemTypeID LEFT JOIN deletedItems d ON d.itemID=i.itemID WHERE ci.collectionID=c.collectionID AND i.libraryID=1 AND d.itemID IS NULL AND t.typeName NOT IN('attachment','note','annotation')) FROM collections c LEFT JOIN collections p ON p.collectionID=c.parentCollectionID AND p.libraryID=1 WHERE c.libraryID=1 ORDER BY c.collectionName,c.key",[],|r|Ok(json!({"libraryId":"0","key":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"parentKey":r.get::<_,Option<String>>(2)?,"itemCount":r.get::<_,i64>(3)?}))))
    }
    pub fn page(
        &self,
        collection: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<Value>, usize)> {
        if !collection.is_empty() {
            key(collection)?;
        }
        self.fallback(|base|{
            let prefix=if collection.is_empty(){String::new()}else{format!("collections/{collection}/")};
            let mut url=tauri::Url::parse(&format!("http://localhost/{prefix}items/top?start={offset}&limit={limit}")).map_err(bad_url)?;
            if !query.is_empty(){url.query_pairs_mut().append_pair("q",query);}
            let (body,total)=get(base,&url.as_str()["http://localhost/".len()..],3)?;
            let objects=body.as_array().ok_or_else(||external("Zotero 列表格式错误"))?;
            let items=objects.iter().map(normalize).collect::<Result<Vec<_>>>()?;
            Ok((items,total.unwrap_or(offset+objects.len())))
        },|c|{
            let from=" FROM items i JOIN itemTypes t ON t.itemTypeID=i.itemTypeID LEFT JOIN deletedItems d ON d.itemID=i.itemID WHERE i.libraryID=1 AND d.itemID IS NULL AND t.typeName NOT IN ('attachment','note','annotation')
             AND (?1='' OR EXISTS(SELECT 1 FROM collectionItems ci JOIN collections c ON c.collectionID=ci.collectionID WHERE ci.itemID=i.itemID AND c.libraryID=1 AND c.key=?1))
             AND (?2='' OR EXISTS(SELECT 1 FROM itemData a JOIN fields f ON f.fieldID=a.fieldID JOIN itemDataValues v ON v.valueID=a.valueID WHERE a.itemID=i.itemID AND f.fieldName='title' AND instr(lower(v.value),lower(?2))>0))";
            let total=c.query_row(&format!("SELECT count(*){from}"),params![collection,query],|r|r.get(0)).map_err(external)?;
            let keys=rows(c,&format!("SELECT i.key{from} ORDER BY i.itemID LIMIT ?3 OFFSET ?4"),params![collection,query,limit,offset],|r|r.get::<_,String>(0))?;
            Ok((keys.iter().map(|s|load(c,s)).collect::<Result<_>>()?,total))
        })
    }
    pub fn item(&self, id: &str) -> Result {
        key(id)?;
        self.fallback(
            |base| {
                let item = normalize(&get(base, &format!("items/{id}"), 3)?.0)?;
                if item["key"] != id {
                    return Err(external("Zotero 返回了其他条目"));
                }
                Ok(item)
            },
            |c| load(c, id),
        )
    }
    pub fn attachments(&self, parent: &str) -> Result<Vec<Attachment>> {
        key(parent)?;
        let list=self.fallback(|base|{
            Ok(api_all(base,&format!("items/{parent}/children"))?.into_iter().filter(|v|v["data"]["itemType"]=="attachment").map(|v|{
                let d=&v["data"];
                let mut path=text(d,"path").to_owned();
                if path.is_empty(){for name in ["enclosure","linkedFile","importedFile"]{
                    if let Ok(url)=tauri::Url::parse(text(&v["links"][name],"href")){
                        if let Ok(file)=url.to_file_path(){path=file.to_string_lossy().to_string();break}
                    }
                }}
                (d["key"].as_str().unwrap_or(text(&v,"key")).to_owned(),text(d,"contentType").to_owned(),path,d["filename"].as_str().unwrap_or(text(d,"title")).to_owned(),d["linkMode"]=="linked_file"||d["linkMode"]==2)
            }).collect())
        },|c|rows(c,"SELECT a.key,COALESCE(f.contentType,''),COALESCE(f.path,''),f.linkMode=2 FROM items p JOIN itemAttachments f ON f.parentItemID=p.itemID JOIN items a ON a.itemID=f.itemID WHERE p.key=? AND p.libraryID=1 AND a.libraryID=1 AND NOT EXISTS(SELECT 1 FROM deletedItems d WHERE d.itemID=p.itemID OR d.itemID=a.itemID) ORDER BY a.itemID",[parent],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,String::new(),r.get::<_,bool>(3)?))))?;
        let mut attachments = Vec::new();
        for (id, mime, path, name, linked) in list {
            key(&id)?;
            let storage = path.strip_prefix("storage:").unwrap_or(&path);
            let filename = if name.is_empty() {
                storage.rsplit(['/', '\\']).next().unwrap_or_default()
            } else {
                &name
            };
            if !mime.eq_ignore_ascii_case("application/pdf")
                && !filename.to_lowercase().ends_with(".pdf")
                && !path.to_lowercase().ends_with(".pdf")
            {
                continue;
            }
            let resolved = if let Some(tail) = path.strip_prefix("attachments:") {
                self.linked
                    .as_ref()
                    .and_then(|base| safe_under(base, Path::new(tail)))
            } else if linked && Path::new(&path).is_absolute() && !path.starts_with(['\\', '/']) {
                Path::new(&path).canonicalize().ok()
            } else if linked && cfg!(unix) && path.starts_with('/') && !path.starts_with("//") {
                Path::new(&path).canonicalize().ok()
            } else {
                self.dir
                    .as_ref()
                    .and_then(|dir| safe_under(dir, &Path::new("storage").join(&id).join(filename)))
            }
            .filter(|p| {
                p.is_file() && p.extension().is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
            });
            attachments.push(Attachment{view:json!({"key":id,"title":filename,"filename":filename,"contentType":mime,"resolvable":resolved.is_some()}),key:id,path:resolved});
        }
        Ok(attachments)
    }
}
fn bad_url(e: impl std::fmt::Display) -> AppError {
    bad(e.to_string())
}
fn safe_under(root: &Path, tail: &Path) -> Option<PathBuf> {
    if tail
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let file = root.join(tail).canonicalize().ok()?;
    file.starts_with(root).then_some(file)
}
fn normalize(v: &Value) -> Result {
    let mut data = v["data"]
        .as_object()
        .cloned()
        .ok_or_else(|| external("Zotero 条目格式错误"))?;
    let item_key = key(data
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or(text(v, "key")))?
    .to_owned();
    for k in [
        "Raw",
        "raw",
        "libraryID",
        "libraryId",
        "itemID",
        "deleted",
        "Deleted",
        "attachmentKey",
        "source",
        "sourceState",
        "fileState",
        "filePath",
    ] {
        data.remove(k);
    }
    data.insert("key".into(), json!(item_key));
    data.entry("version")
        .or_insert_with(|| json!(v["version"].as_i64().unwrap_or(0)));
    for k in ["creators", "tags", "collections"] {
        data.entry(k).or_insert_with(|| json!([]));
    }
    for k in [
        "title",
        "DOI",
        "url",
        "abstractNote",
        "extra",
        "language",
        "publicationTitle",
        "itemType",
        "date",
    ] {
        data.entry(k).or_insert_with(|| json!(""));
    }
    Ok(Value::Object(data))
}
fn load(c: &Connection, id: &str) -> Result {
    let (n,version,kind):(i64,i64,String)=c.query_row("SELECT i.itemID,i.version,t.typeName FROM items i JOIN itemTypes t ON t.itemTypeID=i.itemTypeID LEFT JOIN deletedItems d ON d.itemID=i.itemID WHERE i.libraryID=1 AND i.key=? AND d.itemID IS NULL AND t.typeName NOT IN('attachment','note','annotation')",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(external)?.ok_or_else(||absent("Zotero 条目不存在"))?;
    let mut data = json!({"key":id,"version":version,"itemType":kind});
    for (k,v) in rows(c,"SELECT f.fieldName,CAST(v.value AS TEXT) FROM itemData d JOIN fields f ON d.fieldID=f.fieldID JOIN itemDataValues v ON d.valueID=v.valueID WHERE d.itemID=?",[n],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))? {data[k]=json!(v)}
    data["creators"]=json!(rows(c,"SELECT c.firstName,c.lastName,c.fieldMode,t.creatorType FROM itemCreators i JOIN creators c ON i.creatorID=c.creatorID JOIN creatorTypes t ON t.creatorTypeID=i.creatorTypeID WHERE i.itemID=? ORDER BY i.orderIndex",[n],|r|{
        let mut creator=json!({"firstName":r.get::<_,String>(0)?,"lastName":r.get::<_,String>(1)?,"creatorType":r.get::<_,String>(3)?});
        if r.get::<_,i64>(2)?==1{creator["name"]=creator["lastName"].clone();}
        Ok(creator)
    })?);
    data["tags"]=json!(rows(c,"SELECT t.name,i.type FROM itemTags i JOIN tags t ON i.tagID=t.tagID WHERE i.itemID=? ORDER BY t.name",[n],|r|Ok(json!({"tag":r.get::<_,String>(0)?,"type":r.get::<_,i64>(1)?})))?);
    data["collections"]=json!(rows(c,"SELECT c.key FROM collectionItems i JOIN collections c ON c.collectionID=i.collectionID WHERE i.itemID=? AND c.libraryID=1 ORDER BY c.key",[n],|r|r.get::<_,String>(0))?);
    normalize(&json!({"data":data}))
}
pub(super) fn creators(meta: &Value) -> Vec<String> {
    array(meta, "creators")
        .iter()
        .map(|a| {
            a["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!("{} {}", text(a, "lastName"), text(a, "firstName"))
                        .trim()
                        .to_string()
                })
        })
        .filter(|s| !s.is_empty())
        .collect()
}
pub(super) fn year(meta: &Value) -> Option<i64> {
    text(meta, "date")
        .split(|c: char| !c.is_ascii_digit())
        .find(|s| s.len() == 4)?
        .parse()
        .ok()
}
pub(super) fn dispatch(h: &LibraryHandlers, ch: &str, m: &Args) -> Result {
    if let Some(id) = m.get("libraryId") {
        personal(id.as_str().ok_or_else(|| bad("libraryId 必须是字符串"))?)?
    }
    let r = Reader::open(h)?;
    if ch == "literature.zotero.status" {
        reject_unknown(m, &["refresh"], ch)?;
        return Ok(
            json!({"available":r.mode()!="unavailable","mode":r.mode(),"dataDir":r.dir,"profileDir":r.profile,"databasePath":r.dir.as_ref().map(|p|p.join("zotero.sqlite")),"storageDir":r.dir.as_ref().map(|p|p.join("storage")),"localApiUrl":r.base,"lastError":r.error,"diagnostics":r.error.iter().collect::<Vec<_>>() }),
        );
    }
    r.require()?;
    match ch {
        "literature.zotero.libraries" => {
            Ok(json!([{"id":"0","name":"我的文库","type":"user","itemCount":null}]))
        }
        "literature.zotero.collections" => {
            reject_unknown(m, &["libraryId"], ch)?;
            required_string(m, "libraryId")?;
            Ok(json!(r.collections()?))
        }
        "literature.zotero.items" => {
            reject_unknown(
                m,
                &["libraryId", "collectionKey", "query", "limit", "offset"],
                ch,
            )?;
            required_string(m, "libraryId")?;
            let offset = optional_u64(m, "offset")?.unwrap_or(0).min(i64::MAX as u64) as usize;
            let limit = optional_u64(m, "limit")?.unwrap_or(50).clamp(1, 100) as usize;
            let (meta, total) = r.page(
                &optional_string(m, "collectionKey")?.unwrap_or_default(),
                &optional_string(m, "query")?.unwrap_or_default(),
                offset,
                limit,
            )?;
            let mut items = Vec::new();
            for value in meta {
                let attachments = r
                    .attachments(text(&value, "key"))?
                    .into_iter()
                    .map(|a| a.view)
                    .collect::<Vec<_>>();
                items.push(json!({"libraryId":"0","key":value["key"],"itemType":value["itemType"],"title":value["title"],"creators":creators(&value),"year":year(&value).map(|n|n.to_string()),"doi":value["DOI"].as_str().filter(|s|!s.is_empty()),"collections":value["collections"],"attachments":attachments,"metadata":value}));
            }
            let next = offset + items.len();
            Ok(
                json!({"items":items,"total":total,"nextCursor":(next<total).then(||next.to_string())}),
            )
        }
        _ => Err(bad("未知 Zotero 命令")),
    }
}
