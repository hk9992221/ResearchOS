//! Literature provider requests use fixed origins. Identifiers and queries are encoded data.
use super::{
    catalog::{clean, doi, item_type, normalize},
    common::*,
};
use std::{collections::HashSet, time::Duration};

fn plain(value: &Value) -> String {
    static TAGS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let value = value.as_array().and_then(|a| a.first()).unwrap_or(value);
    let s = value.as_str().unwrap_or_default();
    let s = TAGS
        .get_or_init(|| regex::Regex::new("</?[a-zA-Z][^<>]*>").unwrap())
        .replace_all(s, " ");
    clean(&quick_xml::escape::unescape(&s).unwrap_or_else(|_| s.clone()))
}
fn parse(v: &Value, graph: bool) -> Result {
    let authors = array(v, if graph { "authors" } else { "author" })
        .iter()
        .map(|creator| {
            if !text(creator, "name").is_empty() {
                text(creator, "name").to_owned()
            } else {
                [text(creator, "family"), text(creator, "given")]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        })
        .collect::<Vec<_>>();
    let mut data = if graph {
        json!({"title":plain(&v["title"]),"authors":authors,"itemType":item_type(v["publicationTypes"][0].as_str().unwrap_or_default()),"year":v["year"],"publishedDate":v["publicationDate"],"venue":v["journal"].get("name").unwrap_or(&v["venue"]),"doi":v["externalIds"]["DOI"],"url":v["url"],"abstract":plain(&v["abstract"]),"volume":v["journal"]["volume"],"pages":v["journal"]["pages"]})
    } else {
        let date = ["published", "issued", "published-print", "published-online"]
            .iter()
            .find_map(|&k| v[k]["date-parts"][0].as_array().filter(|a| !a.is_empty()));
        let year = date.and_then(|a| a.first()?.as_u64());
        let published = date.map(|a| {
            a.iter()
                .take(3)
                .filter_map(Value::as_u64)
                .map(|n| format!("{n:02}"))
                .collect::<Vec<_>>()
                .join("-")
        });
        json!({"title":plain(&v["title"]),"authors":authors,"itemType":item_type(text(v,"type")),"year":year,"publishedDate":published,"venue":plain(&v["container-title"]),"doi":v["DOI"],"url":v["URL"],"abstract":plain(&v["abstract"]),"volume":v["volume"],"issue":v["issue"],"pages":v["page"]})
    };
    let references = array(v, "reference")
        .iter()
        .filter_map(|v| doi(text(v, "DOI")))
        .take(500)
        .collect::<Vec<_>>();
    if !references.is_empty() {
        data["references"] = json!(references)
    }
    normalize(data, false)
}
pub(super) fn search(
    h: &LibraryHandlers,
    kind: &str,
    value: &str,
    limit: usize,
    feed: bool,
) -> Result<Vec<Value>> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 2048 {
        return Err(invalid("请提供有效检索内容", "value"));
    }
    let graph = matches!(kind, "cites" | "references");
    let base = if let Some(port) = h.discovery_port {
        format!("http://127.0.0.1:{port}")
    } else if graph {
        "https://api.semanticscholar.org".into()
    } else {
        "https://api.crossref.org".into()
    };
    let mut url = url::Url::parse(&base).map_err(external)?;
    let id = if graph || kind == "doi" {
        Some(doi(value).ok_or_else(|| invalid("请输入有效 DOI", "value"))?)
    } else {
        None
    };
    if graph {
        let mut path = url.path_segments_mut().map_err(|_| bad("检索地址无效"))?;
        path.extend([
            "graph",
            "v1",
            "paper",
            &format!("DOI:{}", id.as_deref().unwrap_or_default()),
            if kind == "cites" {
                "citations"
            } else {
                "references"
            },
        ]);
        drop(path);
        url.query_pairs_mut().append_pair("limit",&limit.to_string()).append_pair("fields","title,authors,year,publicationDate,publicationTypes,venue,journal,externalIds,url,abstract");
    } else {
        url.set_path("/works");
        if let Some(id) = id {
            url.path_segments_mut()
                .map_err(|_| bad("检索地址无效"))?
                .push(&id);
        } else {
            let field = match kind {
                "keyword" => "query",
                "author" => "query.author",
                "title" => "query.title",
                "journal" => "query.container-title",
                _ => return Err(invalid("未知的检索类型", "kind")),
            };
            let mut q = url.query_pairs_mut();
            let mut filters = Vec::new();
            if kind == "journal"
                && regex::Regex::new(r"^\d{4}-\d{3}[\dxX]$")
                    .map_err(db)?
                    .is_match(value)
            {
                filters.push(format!("issn:{}", value.to_uppercase()));
            } else if kind == "journal" && feed && !value.contains(',') {
                filters.push(format!("container-title:{value}"));
            } else {
                q.append_pair(field, value);
            }
            q.append_pair("rows",&limit.to_string()).append_pair("select","DOI,title,author,type,published,issued,container-title,URL,abstract,volume,issue,page");
            if feed {
                let since = chrono::Utc::now().date_naive() - chrono::Duration::days(90);
                filters.push(format!("from-pub-date:{since}"));
                q.append_pair("sort", "published")
                    .append_pair("order", "desc");
            }
            if !filters.is_empty() {
                q.append_pair("filter", &filters.join(","));
            }
        }
    }
    if h.discovery_port.is_none() && std::env::var_os("RESEARCHOS_ISOLATED_ROOT").is_some() {
        return Err(external("隔离模式仅允许本机文献源"));
    }
    let mut config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(0)
        .http_status_as_error(false);
    if h.discovery_port.is_some() {
        config = config.proxy(None)
    }
    let agent = ureq::Agent::new_with_config(config.build());
    let mut response = agent
        .get(url.as_str())
        .header("Accept", "application/json")
        .header("User-Agent", "ResearchOS/2.0")
        .call()
        .map_err(|_| external("文献服务暂不可用"))?;
    if response.status().as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !response.status().is_success() {
        return Err(external(format!("文献服务返回 {}", response.status())));
    }
    let raw = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_vec()
        .map_err(external)?;
    let data: Value = serde_json::from_slice(&raw).map_err(external)?;
    let rows = if graph {
        data["data"].as_array().map(Vec::as_slice)
    } else if kind == "doi" && data["message"].is_object() {
        Some(std::slice::from_ref(&data["message"]))
    } else {
        data["message"]["items"].as_array().map(Vec::as_slice)
    }
    .ok_or_else(|| external("文献服务返回格式错误"))?;
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for row in rows {
        let record = if graph {
            &row[if kind == "cites" {
                "citingPaper"
            } else {
                "citedPaper"
            }]
        } else {
            row
        };
        let parsed = parse(record, graph)?;
        let key = parsed["doi"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "{}/{}",
                    text(&parsed, "title").to_lowercase(),
                    parsed["year"]
                )
            });
        if !text(&parsed, "title").is_empty() && seen.insert(key) {
            results.push(parsed)
        }
        if results.len() >= limit {
            break;
        }
    }
    Ok(results)
}
pub(super) fn metadata(h: &LibraryHandlers, l: &Literature, m: &Args) -> Result {
    reject_unknown(m, &["projectId", "paperId"], "metadata")?;
    let row = l.get_paper(&required_id(m, "projectId")?, &required_id(m, "paperId")?)?;
    let mut title = text(&row, "title").to_owned();
    let mut id = doi(text(&row, "doi"))
        .or_else(|| doi(text(&row["metadata"], "url")))
        .or_else(|| doi(&title));
    if id.is_none() {
        let doc = super::transfer::local(l, &row)
            .ok()
            .filter(|path| {
                path.metadata()
                    .is_ok_and(|meta| meta.len() <= 64 * 1024 * 1024)
            })
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| super::pdf::parse(&bytes).ok());
        if let Some(doc) = doc {
            for block in doc.blocks.iter().filter(|b| b.page_no == 1) {
                if id.is_none() {
                    id = doi(&block.text)
                }
            }
            if row["zoteroLibraryId"] == "local" && text(&row, "authors").is_empty() {
                if let Some(block) = doc.blocks.iter().find(|b| {
                    b.page_no == 1
                        && (12..=240).contains(&b.text.chars().count())
                        && !b.text.contains('@')
                        && !["abstract", "http", "arxiv", "copyright", "www."]
                            .iter()
                            .any(|s| b.text.to_lowercase().starts_with(s))
                }) {
                    title = block.text.clone()
                }
            }
        }
    }
    if let Some(id) = id {
        return Ok(json!(search(h, "doi", &id, 1, false)?));
    }
    if title.trim().is_empty() {
        return Ok(json!([]));
    }
    Ok(json!(search(
        h,
        "title",
        &title.chars().take(240).collect::<String>(),
        5,
        false
    )?))
}
