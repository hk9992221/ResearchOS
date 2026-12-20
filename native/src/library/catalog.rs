//! Citation normalization, import and project-local metadata overrides.
use super::{bibliography, chunk::hash_text, common::*};
use regex::Regex;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

pub(super) fn doi(raw: &str) -> Option<String> {
    static PATTERN: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let found = PATTERN
        .get_or_init(|| {
            Regex::new(r#"(?i)\b10\.\d{4,9}(?:/|%2f)[^\s<>"'?#\\，。；、）】]+"#).unwrap()
        })
        .find(raw)?
        .as_str();
    if found.len() > 2048 {
        return None;
    }
    let mut s = found
        .trim_end_matches(['.', ',', ';', ':'])
        .to_ascii_lowercase()
        .replace("%2f", "/");
    if s.ends_with(')') && s.matches(')').count() > s.matches('(').count() {
        s.pop();
    }
    Some(s)
}
pub(super) fn item_type(s: &str) -> &'static str {
    match s.to_lowercase().replace([' ', '-', '_'], "").as_str() {
        "article" | "jour" | "jfull" | "journalarticle" => "journalArticle",
        "inproceedings"
        | "conference"
        | "conf"
        | "cpaper"
        | "conferencepaper"
        | "conferenceproceedings"
        | "proceedingsarticle" => "conferencePaper",
        "book" | "editedbook" | "ebook" | "monograph" => "book",
        "incollection" | "inbook" | "chap" | "booksection" | "bookchapter" => "bookSection",
        "thesis" | "thes" | "dissertation" | "phdthesis" | "mastersthesis" => "thesis",
        "rprt" | "report" | "techreport" => "report",
        "preprint" | "postedcontent" => "preprint",
        _ => "document",
    }
}
pub(super) fn clean(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
pub(super) fn normalize(mut v: Value, strict: bool) -> Result {
    let title = clean(text(&v, "title"));
    if title.is_empty() && strict {
        return Err(invalid("请填写文献标题", "title"));
    }
    let names = super::string_array(&v["authors"], "authors")?
        .into_iter()
        .map(|s| clean(&s))
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>();
    let raw = text(&v, "doi");
    let id = doi(raw);
    if strict && !raw.trim().is_empty() && id.is_none() {
        return Err(invalid("DOI 格式无效", "doi"));
    }
    let url = url::Url::parse(text(&v, "url")).ok().filter(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.username().is_empty()
            && u.password().is_none()
            && u.as_str().len() <= 8192
    });
    let id = id.or_else(|| url.as_ref().and_then(|u| doi(u.as_str())));
    v["title"] = json!(title);
    v["authors"] = json!(names);
    v["doi"] = json!(id);
    v["url"] = json!(url.map(|u| u.to_string()));
    if v["year"].as_u64().is_some_and(|n| !(1..=9999).contains(&n))
        || !v["year"].is_null() && !v["year"].is_u64()
    {
        return Err(invalid("年份无效", "year"));
    }
    if let Some(map) = v.as_object_mut() {
        map.retain(|_, value| !value.is_null() && value != "");
    }
    Ok(v)
}
fn to_metadata(v: &Value) -> Value {
    let creators = array(v, "authors")
        .iter()
        .filter_map(Value::as_str)
        .map(|s| match s.split_once(',') {
            Some((a, b)) => {
                json!({"creatorType":"author","lastName":a.trim(),"firstName":b.trim()})
            }
            None => json!({"creatorType":"author","name":s,"lastName":"","firstName":""}),
        })
        .collect::<Vec<_>>();
    let mut meta = json!({"title":v["title"],"creators":creators});
    for (source, dest) in [
        ("itemType", "itemType"),
        ("doi", "DOI"),
        ("venue", "publicationTitle"),
        ("abstract", "abstractNote"),
        ("url", "url"),
        ("citationKey", "citationKey"),
        ("volume", "volume"),
        ("issue", "issue"),
        ("pages", "pages"),
        ("references", "references"),
    ] {
        if !v[source].is_null() {
            meta[dest] = v[source].clone()
        }
    }
    if v["publishedDate"].is_string() {
        meta["date"] = v["publishedDate"].clone()
    } else if let Some(year) = v["year"].as_i64() {
        meta["date"] = json!(year.to_string())
    }
    meta
}
pub(super) fn citation(meta: &Value) -> Value {
    let names = array(meta, "creators")
        .iter()
        .filter(|creator| matches!(text(creator, "creatorType"), "" | "author"))
        .map(|creator| {
            if !text(creator, "name").is_empty() {
                text(creator, "name").to_string()
            } else {
                [text(creator, "lastName"), text(creator, "firstName")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        })
        .collect::<Vec<_>>();
    json!({"title":meta["title"],"year":super::zotero::year(meta),"authors":names,"doi":meta.get("DOI").unwrap_or(&meta["doi"]),"venue":meta["publicationTitle"],"url":meta["url"]})
}
fn import(l: &Literature, p: &str, m: &Args, actor: &str) -> Result {
    let folder = optional_string(m, "folderId")?;
    if let Some(id) = &folder {
        l.project_handle(p)?
            .with_app(|c| super::folders::require(c, id))?;
    }
    let entries = values(m, "entries")?
        .iter()
        .map(|v| normalize(v.clone(), true))
        .collect::<Result<Vec<_>>>()?;
    if entries.is_empty() {
        return Err(invalid("请选择至少一条文献", "entries"));
    }
    let folders = folder.into_iter().collect::<Vec<_>>();
    let mut known: HashMap<String, String> = l
        .pages(p, &json!({}))?
        .iter()
        .filter_map(|row| Some((doi(text(row, "doi"))?, text(row, "id").into())))
        .collect();
    let mut imported = 0;
    for entry in &entries {
        let value = entry["doi"].as_str().map(|s| json!(s)).unwrap_or_else(|| {
            json!([
                entry["title"],
                entry["year"],
                entry["authors"],
                entry["venue"]
            ])
        });
        let key = format!(
            "ref_{}",
            hash_text(&value.to_string().nfkc().collect::<String>().to_lowercase())
        );
        let old = known.get(text(entry, "doi")).cloned();
        let (id, fresh) = if let Some(id) = old {
            (id, false)
        } else {
            l.global()?.with_app(|c|{
                let id=new_id();
                let now=now_iso();
                let changes=c.execute("INSERT INTO papers(id,zotero_library_id,zotero_key,metadata,file_state,imported_at,updated_at) VALUES(?,'local',?,?,'missing',?,?) ON CONFLICT(zotero_library_id,zotero_key) DO NOTHING",params![id,key,to_metadata(entry).to_string(),now,now]).map_err(db)?;
                if changes>0{return Ok((id,true))}
                Ok((c.query_row("SELECT id FROM papers WHERE zotero_library_id='local' AND zotero_key=?",[&key],|r|r.get(0)).map_err(db)?,false))
            })?
        };
        let (linked, _) = super::imports::attach(l, p, &id, &folders, fresh, actor)?;
        if linked {
            imported += 1;
            super::transfer::index(l, &id, false)?;
        }
        if let Some(k) = entry["doi"].as_str() {
            known.insert(k.into(), id);
        }
    }
    Ok(json!({"imported":imported,"reused":entries.len()-imported}))
}
pub(super) fn dispatch(l: &Literature, ch: &str, m: &Args, actor: &str) -> Result {
    if ch == "literature.library.parseBib" {
        reject_unknown(m, &["format", "text"], ch)?;
        return bibliography::parse(&required_string(m, "format")?, &required_string(m, "text")?);
    }
    let p = &required_id(m, "projectId")?;
    if ch == "literature.papers.bibtex" {
        reject_unknown(m, &["projectId", "paperIds", "filters"], ch)?;
        if m.contains_key("paperIds") == m.contains_key("filters") {
            return Err(bad("请选择文献或筛选条件"));
        }
        let rows = if m.contains_key("paperIds") {
            ids(m, "paperIds")?
                .iter()
                .map(|id| l.get_paper(p, id))
                .collect::<Result<Vec<_>>>()?
        } else {
            l.pages(p, arg(m, "filters")?)?
        };
        return Ok(bibliography::export(&rows));
    }
    l.require_active(p)?;
    if ch == "literature.library.importEntries" {
        reject_unknown(m, &["projectId", "entries", "folderId"], ch)?;
        return import(l, p, m, actor);
    }
    reject_unknown(m, &["projectId", "paperId", "entry"], ch)?;
    let paper = &required_id(m, "paperId")?;
    let row = l.get_paper(p, paper)?;
    let entry = normalize(arg(m, "entry")?.clone(), true)?;
    let old = &row["metadata"];
    let mut data = to_metadata(&entry);
    if entry["year"].is_number() && entry["year"] == row["year"] {
        data["date"] = old["date"].clone()
    }
    if citation(old)["authors"] == entry["authors"] {
        data["creators"] = old["creators"].clone()
    } else if let Some(creators) = data["creators"].as_array_mut() {
        creators.extend(
            array(old, "creators")
                .iter()
                .filter(|v| !matches!(text(v, "creatorType"), "" | "author"))
                .cloned(),
        )
    }
    let mut meta = obj(old, "metadata")?.clone();
    if meta.contains_key("proceedingsTitle") && entry["venue"].is_string() {
        meta.insert("proceedingsTitle".into(), entry["venue"].clone());
    }
    for k in [
        "authors",
        "creators",
        "year",
        "date",
        "doi",
        "DOI",
        "url",
        "publicationTitle",
        "abstractNote",
        "citationKey",
        "citekey",
        "volume",
        "issue",
        "pages",
        "references",
    ] {
        meta.remove(k);
    }
    meta.extend(obj(&data, "metadata")?.clone());
    l.write(p,|c|{
        linked(c,p,paper)?;
        c.execute("INSERT INTO paper_library(project_id,paper_id,metadata) VALUES(?,?,?) ON CONFLICT(project_id,paper_id) DO UPDATE SET metadata=excluded.metadata",params![p,paper,Value::Object(meta).to_string()]).map_err(db)?;
        activity_as(c,"entity.updated",paper,"修正文献信息",actor)?;
        Ok(json!({"updated":true}))
    })
}
