use super::{
    catalog::{clean, doi, item_type, normalize},
    common::*,
};
use regex::Regex;
use std::collections::{HashMap, HashSet};

type Fields = HashMap<String, String>;
fn finish(out: &mut Vec<Value>, f: &mut Fields, authors: &mut Vec<String>) -> Result<()> {
    let get = |keys: &[&str]| {
        keys.iter()
            .find_map(|s| f.get(*s).filter(|v| !v.is_empty()).map(String::as_str))
            .unwrap_or("")
    };
    let title = get(&["title", "TI", "T1", "CT", "BT", "%T"]);
    if !title.is_empty() {
        let date = get(&["year", "date", "PY", "Y1", "DA", "%D"]);
        let year = date
            .split(|c: char| !c.is_ascii_digit())
            .find(|s| s.len() == 4)
            .and_then(|n| n.parse::<u32>().ok());
        let mut pages = get(&["pages", "SP", "%P"]).to_string();
        let end = get(&["EP"]);
        if !pages.is_empty() && !end.is_empty() && pages != end {
            pages.push('-');
            pages.push_str(end)
        }
        let entry = json!({"title":title,"authors":authors,"itemType":item_type(get(&["itemType","ref-type","TY","%0"])),"year":year,
            "doi":get(&["doi","electronic-resource-num","DO","M3","%R"]),"url":get(&["url","UR","%U"]),
            "citationKey":get(&["key","label","LB","ID","%F"]),"volume":get(&["volume","VL","%V"]),"issue":get(&["number","issue","IS","%N"]),
            "venue":get(&["journal","journaltitle","booktitle","secondary-title","full-title","JF","JO","T2","JA","J2","BT","%J","%B"]),"abstract":get(&["abstract","AB","N2","%X"]),"pages":pages});
        out.push(normalize(entry, false)?);
    }
    f.clear();
    authors.clear();
    Ok(())
}
fn untex(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' => {}
            '\\' if chars.peek().is_some_and(|v| "{}&%$#_".contains(*v)) => {
                out.push(chars.next().unwrap())
            }
            '\\' if chars.peek().is_some_and(char::is_ascii_alphabetic) => {
                let mut cmd = String::new();
                while chars.peek().is_some_and(char::is_ascii_alphabetic) {
                    cmd.push(chars.next().unwrap());
                }
                match cmd.as_str() {
                    "textbackslash" => out.push('\\'),
                    "textbraceleft" => out.push('{'),
                    "textbraceright" => out.push('}'),
                    "textasciitilde" => out.push('~'),
                    "textasciicircum" => out.push('^'),
                    "emph" | "textit" | "textbf" | "textsc" | "textrm" => {}
                    _ => {
                        out.push('\\');
                        out.push_str(&cmd)
                    }
                }
            }
            _ => out.push(c),
        }
    }
    clean(&out)
}
fn authors_of(raw: &str) -> Vec<String> {
    let mut authors = Vec::new();
    let (mut depth, mut start) = (0_usize, 0);
    for (i, c) in raw.char_indices() {
        if c == '{' {
            depth += 1
        } else if c == '}' {
            depth = depth.saturating_sub(1)
        }
        if depth == 0
            && raw[i..]
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case(" and "))
        {
            authors.push(untex(&raw[start..i]));
            start = i + 5
        }
    }
    authors.push(untex(&raw[start..]));
    authors
}
struct Bib<'a> {
    s: &'a str,
    at: usize,
}
impl Bib<'_> {
    fn cur(&self) -> Option<u8> {
        self.s.as_bytes().get(self.at).copied()
    }
    fn skip(&mut self) {
        loop {
            match self.cur() {
                Some(b'%') => {
                    while !matches!(self.cur(), None | Some(b'\n')) {
                        self.at += 1
                    }
                }
                Some(x) if x.is_ascii_whitespace() => self.at += 1,
                _ => break,
            }
        }
    }
    fn word(&mut self, stops: &[u8]) -> &str {
        let start = self.at;
        while self.cur().is_some_and(|c| !stops.contains(&c)) {
            self.at += 1
        }
        &self.s[start..self.at]
    }
    fn group(&mut self) -> Result<String> {
        let close = match self.cur() {
            Some(b'(') => b')',
            Some(b'{') => b'}',
            _ => b'"',
        };
        self.at += 1;
        let start = self.at;
        let mut depth = 0;
        while let Some(c) = self.cur() {
            self.at += 1;
            if c == b'\\' {
                if self.cur().is_some() {
                    self.at += 1;
                }
            } else if c == close && depth == 0 {
                return Ok(self.s[start..self.at - 1].to_owned());
            } else if c == b'{' {
                depth += 1
            } else if c == b'}' && depth > 0 {
                depth -= 1
            }
        }
        Err(bad("BibTeX 字段缺少结束符"))
    }
}
fn bibtex(input: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut strings = Fields::new();
    let mut b = Bib { s: input, at: 0 };
    let mut expanded = 0;
    while b.cur().is_some() {
        b.skip();
        if b.cur() != Some(b'@') {
            b.word(b"@%");
            continue;
        }
        b.at += 1;
        let kind = b.word(b" \r\n\t({").to_lowercase();
        b.skip();
        let close = match b.cur() {
            Some(b'(') => b')',
            Some(b'{') => b'}',
            _ => return Err(bad("BibTeX 条目格式错误")),
        };
        if matches!(kind.as_str(), "comment" | "preamble") {
            b.group()?;
            continue;
        }
        b.at += 1;
        let mut fields = Fields::new();
        let mut authors = Vec::new();
        if kind != "string" {
            fields.insert("itemType".into(), kind.clone());
            fields.insert("key".into(), clean(b.word(&[b',', close])));
        }
        loop {
            b.skip();
            match b.cur() {
                None => return Err(bad("BibTeX 条目缺少结束符")),
                Some(c) if c == close => {
                    b.at += 1;
                    break;
                }
                Some(b',') => {
                    b.at += 1;
                    continue;
                }
                _ => {}
            }
            let field = b.word(b"= \t\r\n,{}()").to_lowercase();
            b.skip();
            if field.is_empty() || b.cur() != Some(b'=') {
                return Err(bad("BibTeX 字段格式错误"));
            }
            b.at += 1;
            let mut value = String::new();
            loop {
                b.skip();
                if matches!(b.cur(), Some(b'"' | b'{')) {
                    value += &b.group()?
                } else {
                    let word = b.word(b" \t\r\n#%,})");
                    let part = strings
                        .get(&word.to_lowercase())
                        .map(String::as_str)
                        .unwrap_or(word);
                    expanded += part.len();
                    if expanded > 16 * 1024 * 1024 {
                        return Err(AppError::new(
                            ErrorCode::LimitExceeded,
                            "BibTeX 字符串展开过长",
                        ));
                    }
                    value += part;
                }
                b.skip();
                if b.cur() != Some(b'#') {
                    break;
                }
                b.at += 1;
            }
            if kind == "string" {
                strings.insert(field, value);
            } else if field == "author" {
                authors = authors_of(&value);
            } else {
                fields.insert(field, untex(&value));
            }
        }
        if kind != "string" {
            finish(&mut out, &mut fields, &mut authors)?
        }
    }
    Ok(out)
}
fn tagged(input: &str) -> Result<Vec<Value>> {
    let pat =
        Regex::new(r"^\s*(?:([A-Za-z][A-Za-z0-9])\s+-|(%[A-Za-z0-9]))\s*(.*)$").map_err(db)?;
    let mut fields = Fields::new();
    let mut authors = Vec::new();
    let mut out = Vec::new();
    let mut records = Vec::<(String, String)>::new();
    for line in input.lines() {
        if let Some(hit) = pat.captures(line) {
            let tag = hit
                .get(1)
                .or_else(|| hit.get(2))
                .unwrap()
                .as_str()
                .to_uppercase();
            records.push((tag, hit[3].to_string()))
        } else if let Some((_, v)) = records.last_mut() {
            v.push(' ');
            v.push_str(line)
        }
    }
    for (k, v) in records {
        if matches!(k.as_str(), "TY" | "ER" | "%0") {
            finish(&mut out, &mut fields, &mut authors)?;
        }
        if matches!(k.as_str(), "AU" | "A1" | "%A") {
            authors.push(clean(&v))
        } else {
            fields.entry(k).or_insert_with(|| clean(&v));
        }
    }
    finish(&mut out, &mut fields, &mut authors)?;
    Ok(out)
}
fn endnote(input: &str) -> Result<Vec<Value>> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(input);
    let mut fields = Fields::new();
    let mut authors = Vec::new();
    let mut out = Vec::new();
    let mut tag = String::new();
    let mut value = String::new();
    let mut depth = 0usize;
    loop {
        match reader
            .read_event()
            .map_err(|_| bad("EndNote XML 格式错误"))?
        {
            Event::Start(e) => {
                depth += 1;
                let k = e.name().as_ref().to_owned();
                if matches!(
                    k.as_str(),
                    "ref-type"
                        | "title"
                        | "author"
                        | "year"
                        | "secondary-title"
                        | "full-title"
                        | "electronic-resource-num"
                        | "doi"
                        | "url"
                        | "label"
                        | "volume"
                        | "number"
                        | "pages"
                        | "abstract"
                ) {
                    if k == "ref-type" {
                        for a in e.attributes().flatten() {
                            if a.key.as_ref() == "name" {
                                fields.insert(k.clone(), a.value.into_owned());
                            }
                        }
                    }
                    tag = k;
                    value.clear();
                }
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                if e.name().as_ref() == tag {
                    if tag == "author" {
                        authors.push(clean(&value))
                    } else {
                        fields.entry(tag.clone()).or_insert_with(|| clean(&value));
                    }
                    tag.clear();
                    value.clear();
                }
                if e.name().as_ref() == "record" {
                    finish(&mut out, &mut fields, &mut authors)?;
                }
            }
            Event::Text(e) => value += e.as_ref(),
            Event::CData(e) => value += e.as_ref(),
            Event::GeneralRef(e) => {
                let name = e.as_ref();
                let entity = format!("&{name};");
                value +=
                    &quick_xml::escape::unescape(&entity).map_err(|_| bad("XML 字符引用无效"))?;
            }
            Event::DocType(_) => return Err(bad("不接受 XML 文档类型定义")),
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 {
        return Err(bad("EndNote XML 格式错误"));
    }
    Ok(out)
}
pub(super) fn parse(format: &str, s: &str) -> Result {
    if s.len() > 8 * 1024 * 1024 {
        return Err(bad("文件超过 8 MiB"));
    }
    let s = s.trim_start_matches('\u{feff}');
    let entries = match format {
        "bibtex" => bibtex(s)?,
        "endnote" if s.trim_start().starts_with('<') => endnote(s)?,
        "ris" | "endnote" => tagged(s)?,
        _ => return Err(invalid("不支持的书目格式", "format")),
    };
    Ok(json!(entries))
}
fn tex(value: &str) -> String {
    let mut out = String::new();
    for c in clean(value).chars() {
        match c {
            '\\' => out += r"\textbackslash{}",
            '{' => out += r"\textbraceleft{}",
            '}' => out += r"\textbraceright{}",
            '~' => out += r"\textasciitilde{}",
            '^' => out += r"\textasciicircum{}",
            '&' | '%' | '$' | '#' | '_' => {
                out.push('\\');
                out.push(c)
            }
            _ => out.push(c),
        }
    }
    out
}
fn verbatim(v: &str) -> String {
    v.replace('%', "%25")
        .replace(' ', "%20")
        .replace('{', "%7B")
        .replace('}', "%7D")
        .replace('\\', "%5C")
}
pub(super) fn export(rows: &[Value]) -> Value {
    let mut used = HashSet::new();
    let mut keys = Args::new();
    let mut incomplete = Vec::new();
    let mut content = Vec::new();
    for row in rows {
        let meta = &row["metadata"];
        let id = text(row, "id");
        let kind = match text(meta, "itemType") {
            "journalArticle" | "magazineArticle" | "newspaperArticle" => "article",
            "conferencePaper" => "inproceedings",
            "book" => "book",
            "bookSection" => "incollection",
            "report" => "techreport",
            "thesis" if text(meta, "thesisType").to_lowercase().contains("master") => {
                "mastersthesis"
            }
            "thesis" => "phdthesis",
            _ => "misc",
        };
        let custom = [
            text(meta, "citationKey"),
            text(meta, "citekey"),
            text(meta, "extra")
                .lines()
                .find_map(|s| {
                    s.split_once(':')
                        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("citation key"))
                        .map(|(_, v)| v.trim())
                })
                .unwrap_or_default(),
        ]
        .into_iter()
        .find(|s| {
            s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._:+/-".contains(c))
        });
        let fallback = text(row, "zoteroKey")
            .chars()
            .take(if row["zoteroLibraryId"] == "local" {
                12
            } else {
                usize::MAX
            })
            .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
            .collect::<String>();
        let base = custom
            .map(str::to_string)
            .unwrap_or_else(|| format!("ros_{}", if fallback.is_empty() { id } else { &fallback }));
        let mut key = base.clone();
        let mut i = 2;
        while !used.insert(key.to_lowercase()) {
            key = format!("{base}_{i}");
            i += 1;
        }
        keys.insert(id.into(), json!(key));
        let mut fields = Vec::new();
        let mut put = |k: &str, v: String| {
            if !v.is_empty() {
                fields.push(format!("  {k} = {{{v}}}"))
            }
        };
        let title = text(meta, "title");
        if !title.is_empty() {
            put("title", format!("{{{}}}", tex(title)))
        }
        let mut named = false;
        for role in ["author", "editor"] {
            let mut names = Vec::new();
            for c in array(meta, "creators") {
                let r = text(c, "creatorType");
                if !(r == role || r.is_empty() && role == "author") {
                    continue;
                }
                let name = text(c, "name");
                let value = if !name.is_empty() {
                    format!("{{{}}}", tex(name))
                } else {
                    [text(c, "lastName"), text(c, "firstName")]
                        .iter()
                        .filter(|s| !s.is_empty())
                        .map(|s| tex(s))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                if !value.is_empty() {
                    names.push(value);
                }
            }
            if names.is_empty() && role == "author" && !text(meta, "authors").is_empty() {
                names.push(tex(text(meta, "authors")))
            }
            named |= !names.is_empty();
            put(role, names.join(" and "));
        }
        if !named {
            put("key", tex(&key))
        }
        if let Some(year) = row["year"].as_i64() {
            put("year", year.to_string())
        }
        if title.is_empty() || !named || row["year"].is_null() {
            incomplete.push(id)
        }
        match kind {
            "article" => put("journal", tex(text(meta, "publicationTitle"))),
            "incollection" | "inproceedings" => put(
                "booktitle",
                tex([
                    "proceedingsTitle",
                    "conferenceName",
                    "bookTitle",
                    "publicationTitle",
                ]
                .iter()
                .map(|k| text(meta, k))
                .find(|s| !s.is_empty())
                .unwrap_or_default()),
            ),
            "techreport" => put("institution", tex(text(meta, "institution"))),
            "mastersthesis" | "phdthesis" => put("school", tex(text(meta, "university"))),
            _ => {}
        }
        for (k, source) in [
            ("volume", "volume"),
            ("number", "issue"),
            ("pages", "pages"),
            ("series", "series"),
            ("edition", "edition"),
            ("publisher", "publisher"),
            ("address", "place"),
            ("isbn", "ISBN"),
            ("issn", "ISSN"),
        ] {
            let mut value = tex(text(meta, source));
            if k == "pages" {
                value = value.replace("--", "-").replace(['-', '–', '—'], "--")
            }
            put(k, value)
        }
        if let Some(doi) = doi(text(row, "doi")) {
            put("doi", verbatim(&doi))
        }
        if let Ok(url) = url::Url::parse(text(meta, "url")) {
            if matches!(url.scheme(), "http" | "https") {
                put("url", verbatim(url.as_str()))
            }
        }
        content.push(format!("@{kind}{{{key},\n{}\n}}\n", fields.join(",\n")));
    }
    json!({"content":content.join("\n"),"count":content.len(),"incomplete":incomplete.len(),"citeKeys":keys,"incompleteIds":incomplete})
}
