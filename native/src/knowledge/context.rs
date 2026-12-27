//! In-project relations and Markdown links. The graph traverses stored edges
//! only. Text mentions are also returned as backlinks and provenance links.
use super::{
    domain::{Args, Domain},
    markdown,
    reports::{self, paired, short},
    support::*,
    write,
};
use crate::storage::workspace::is_valid_id;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) type Key = (String, String);
pub(super) fn key(kind: &str, id: &str) -> Key {
    (kind.into(), id.into())
}
fn reference(k: &Key) -> Value {
    json!({"type":k.0,"id":k.1})
}
pub(super) struct Edge {
    pub src: Key,
    pub dst: Key,
    pub rel: String,
    pub at: String,
}
impl Edge {
    pub fn other(&self, k: &Key) -> Option<&Key> {
        if &self.src == k {
            Some(&self.dst)
        } else if &self.dst == k {
            Some(&self.src)
        } else {
            None
        }
    }
}
pub(super) struct Data {
    pub rows: BTreeMap<Key, Value>,
    pub links: Vec<Edge>,
    pub notes: Vec<Value>,
    pub evidence: Vec<Value>,
    pub snapshots: Vec<Value>,
}
pub(super) fn digest(raw: &str) -> String {
    let data = parsed(raw);
    let Some(obj) = data.as_object() else {
        return String::new();
    };
    let mut keys = obj.keys().collect::<Vec<_>>();
    keys.sort();
    keys.into_iter()
        .take(3)
        .map(|k| {
            format!(
                "{k}={}",
                obj[k]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| obj[k].to_string())
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
fn mentions(body: &str) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut links = vec![];
    for kind in ["note", "paper", "idea", "experiment"] {
        for part in body.split(&format!("ros://{kind}/")).skip(1) {
            let id = part
                .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
                .next()
                .unwrap_or_default();
            if id.len() == 36 && seen.insert((kind, id)) {
                links.push(json!({"type":kind,"id":id}))
            }
        }
    }
    links
}
impl Data {
    pub fn load(d: &Domain, pid: &str, g: &Connection, c: &Connection) -> Result<Self> {
        let mut rows = BTreeMap::new();
        for (kind,sql) in [
            ("idea","SELECT id,title,status,description,rejection_reason rejectionReason,created_at createdAt,updated_at updatedAt FROM ideas WHERE deleted_at IS NULL"),
            ("experiment","SELECT id,title,created_at createdAt,updated_at updatedAt FROM experiments WHERE deleted_at IS NULL"),
            ("run","SELECT r.id,r.experiment_id experimentId,e.title||' · '||substr(r.id,1,8) title,r.status,r.updated_at updatedAt FROM runs r JOIN experiments e ON e.id=r.experiment_id WHERE r.deleted_at IS NULL AND e.deleted_at IS NULL"),
            ("task","SELECT t.id,t.title,t.blocked,t.updated_at updatedAt,t.\"column\",coalesce(c.is_done,0) done FROM tasks t LEFT JOIN task_columns c ON c.name=t.\"column\" WHERE t.deleted_at IS NULL"),
            ("db_record","SELECT id,title FROM db_records WHERE deleted_at IS NULL")
        ]{
            for mut row in query(c,sql,[])?{
                let desc=text(&row,"description");
                if kind=="idea" && super::html::source(desc).is_some(){
                    row["description"]=json!(super::html::preview(desc));
                }
                rows.insert(key(kind,text(&row,"id")),row);
            }
        }
        let mut notes=query(c,"SELECT id,title,kind,file_path,coalesce(paper_id,'') paperId,created_at createdAt,updated_at updatedAt FROM notes WHERE deleted_at IS NULL ORDER BY updated_at DESC,id",[])?;
        for note in &mut notes {
            let path = write::note_path(d.root(), pid, text(note, "file_path"))?;
            let bytes = write::read_bytes(&path)?.unwrap_or_default();
            let raw = String::from_utf8_lossy(&bytes);
            let body = super::html::references(markdown::split(&raw).body);
            rows.insert(key("note", text(note, "id")), note.clone());
            note["links"] = json!(mentions(&body));
            note["body"] = json!(body);
        }
        let evidence=query(c,"SELECT id,idea_id ideaId,direction,content,source_type sourceType,source_id sourceId,confirmed,created_at createdAt FROM evidence WHERE deleted_at IS NULL ORDER BY created_at DESC,id DESC",[])?;
        for v in &evidence {
            rows.insert(
                key("evidence", text(v, "id")),
                json!({"id":v["id"],"title":short(text(v,"content"),160)}),
            );
        }
        for link in query(
            c,
            "SELECT paper_id,linked_at FROM project_papers WHERE project_id=?",
            [pid],
        )? {
            let id = text(&link, "paper_id");
            let mut p = reports::paper(c, g, d, pid, id, &Value::Null)?;
            p["createdAt"] = link["linked_at"].clone();
            rows.insert(key("paper", id), p);
        }
        let links=query(c,"SELECT src_type,src_id,dst_type,dst_id,relation,created_at FROM entity_relations ORDER BY src_type,src_id,relation,dst_type,dst_id",[])?.iter().map(|v|Edge{
            src:key(text(v,"src_type"),text(v,"src_id")),dst:key(text(v,"dst_type"),text(v,"dst_id")),rel:text(v,"relation").into(),at:text(v,"created_at").into()
        }).collect();
        let snapshots=query(c,"SELECT s.id,s.target_type targetType,s.target_id targetId,s.metrics,s.git_info gitInfo,s.created_at createdAt,
            CASE WHEN s.target_type='run' THEN r.experiment_id ELSE s.target_id END experimentId FROM snapshots s LEFT JOIN runs r ON s.target_type='run' AND r.id=s.target_id AND r.deleted_at IS NULL ORDER BY s.created_at DESC,s.id DESC",[])?;
        Ok(Self {
            rows,
            notes,
            links,
            evidence,
            snapshots,
        })
    }
    pub fn by_type<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> {
        self.rows
            .iter()
            .filter_map(move |((t, _), v)| (t == kind).then_some(v))
    }
    pub fn runs(&self, id: &str) -> Vec<&Value> {
        let mut runs = self
            .by_type("run")
            .filter(|v| v["experimentId"] == id)
            .collect::<Vec<_>>();
        runs.sort_by(|a, b| {
            text(b, "updatedAt")
                .cmp(text(a, "updatedAt"))
                .then(text(b, "id").cmp(text(a, "id")))
        });
        runs
    }
    fn graph(&self, target: &Key, depth: i64) -> Value {
        let mut levels = BTreeMap::from([(target.clone(), 0)]);
        let mut seen = BTreeSet::new();
        let mut edges = vec![];
        let mut truncated = false;
        for hop in 1..=depth {
            for (i, edge) in self.links.iter().enumerate() {
                if levels.get(&edge.src) != Some(&(hop - 1))
                    && levels.get(&edge.dst) != Some(&(hop - 1))
                {
                    continue;
                }
                if edge.src == edge.dst
                    || !self.rows.contains_key(&edge.src)
                    || !self.rows.contains_key(&edge.dst)
                    || !seen.insert(i)
                {
                    continue;
                }
                for k in [&edge.src, &edge.dst] {
                    if levels.contains_key(k) {
                        continue;
                    }
                    if levels.len() >= 24 {
                        truncated = true;
                        continue;
                    }
                    levels.insert(k.clone(), hop);
                }
                if levels.contains_key(&edge.src) && levels.contains_key(&edge.dst) {
                    edges.push(json!({"from":reference(&edge.src),"to":reference(&edge.dst),"relation":edge.rel}));
                }
            }
        }
        let mut nodes=levels.into_iter().map(|(k,n)|json!({"id":k.1,"type":k.0,"kind":k.0,"title":self.rows[&k]["title"],"depth":n,"center":n==0})).collect::<Vec<_>>();
        nodes.sort_by_key(|v| v["depth"].as_u64());
        json!({"center":reference(target),"nodes":nodes,"edges":edges,"truncated":truncated})
    }

    fn summary(&self, t: &Key) -> Result<Value> {
        let row = self.rows.get(t).ok_or_else(|| missing(&t.1))?;
        let mut linked = BTreeMap::from([(t.clone(), String::new())]);
        for edge in &self.links {
            if let Some(other) = edge.other(t) {
                linked.insert(other.clone(), edge.rel.clone());
            }
        }
        if t.0 == "run" {
            linked.insert(key("experiment", text(row, "experimentId")), String::new());
        }
        let mut backlinks = vec![];
        let needle = format!("ros://{}/{}", t.0, t.1);
        for n in &self.notes {
            let body = text(n, "body");
            let id = text(n, "id");
            let own = t.0 == "note" && t.1 == id;
            if own {
                for v in array(&n["links"]) {
                    linked
                        .entry(key(text(v, "type"), text(v, "id")))
                        .or_default();
                }
            }
            let pos = body.find(&needle);
            if (own || pos.is_some()) && !text(n, "paperId").is_empty() {
                linked.entry(key("paper", text(n, "paperId"))).or_default();
            }
            let via = linked.get(&key("note", id)).is_some_and(|r| !r.is_empty())
                || (t.0 == "paper" && n["paperId"] == t.1);
            if own || backlinks.len() >= 20 || (!via && pos.is_none()) {
                continue;
            }
            let start = pos
                .map(|idx| {
                    body[..idx]
                        .chars()
                        .count()
                        .saturating_sub(80)
                        .min(body.chars().count().saturating_sub(160))
                })
                .unwrap_or(0);
            let fragment = body.chars().skip(start).take(160).collect::<String>();
            let snippet = fragment.split_whitespace().collect::<Vec<_>>().join(" ");
            backlinks.push(json!({"noteId":id,"noteTitle":n["title"],"noteKind":n["kind"],"snippet":snippet,"viaRelation":via,"updatedAt":n["updatedAt"]}));
        }
        if t.0 == "run" || t.0 == "experiment" {
            for e in &self.links {
                if e.rel == "validates" && linked.contains_key(&e.src) {
                    linked.entry(e.dst.clone()).or_default();
                }
            }
        }
        for ev in &self.evidence {
            if (ev["sourceType"] == t.0 && ev["sourceId"] == t.1)
                || (t.0 == "evidence" && ev["id"] == t.1)
            {
                linked.entry(key("idea", text(ev, "ideaId"))).or_default();
            }
        }
        let mut ideas = vec![];
        for ((kind, id), r) in &self.rows {
            let k = key(kind, id);
            if kind != "idea" || !linked.contains_key(&k) {
                continue;
            }
            let parent = self
                .links
                .iter()
                .find(|e| e.src == k && e.rel == "derived_from")
                .map(|e| &e.dst.1);
            ideas.push(json!({"id":id,"title":r["title"],"status":r["status"],"rejectionReason":r["rejectionReason"],"derivedFrom":parent,"self":k==*t,"updatedAt":r["updatedAt"]}));
        }
        recent(&mut ideas, 20);
        let mut evidences = vec![];
        for ev in &self.evidence {
            let source = key(text(ev, "sourceType"), text(ev, "sourceId"));
            if !ideas.iter().any(|v| v["id"] == ev["ideaId"]) && source != *t {
                continue;
            }
            if source.0 == "paper" {
                linked.entry(source.clone()).or_default();
            }
            if evidences.len() < 12 {
                evidences.push(json!({"id":ev["id"],"ideaId":ev["ideaId"],"direction":ev["direction"],"content":ev["content"],"confirmed":ev["confirmed"]==1,"source":reference(&source),"createdAt":ev["createdAt"]}));
            }
        }
        for idea in &ideas {
            let k = key("idea", text(idea, "id"));
            for e in &self.links {
                if let Some(other) = e.other(&k) {
                    if other.0 == "paper" || other.0 == "experiment" && e.rel == "validates" {
                        linked.entry(other.clone()).or_default();
                    }
                }
            }
        }
        let (mut experiments, mut papers, mut tasks) = (vec![], vec![], vec![]);
        for (k, relation) in linked {
            let Some(r) = self.rows.get(&k) else { continue };
            match k.0.as_str(){
                "experiment"=>{
                    let runs=self.runs(&k.1);
                    let metric=self.snapshots.iter().find(|v|v["experimentId"]==k.1).map(|v|digest(text(v,"metrics"))).unwrap_or_default();
                    experiments.push(json!({"id":k.1,"title":r["title"],"runCount":runs.len(),"latestRunId":runs.first().map(|v|&v["id"]),"latestStatus":runs.first().map(|v|text(v,"status")).unwrap_or_default(),"metric":metric,"self":k==*t,"updatedAt":r["updatedAt"]}));
                }
                "paper"=>papers.push(json!({"id":k.1,"title":r["title"],"year":if r["year"]==0{String::new()}else{r["year"].to_string()},"hasCopy":r["missing"]==false})),
                "task"=>tasks.push(json!({"id":k.1,"title":r["title"],"column":r["column"],"blocked":r["blocked"]==1,"done":r["done"]==1||matches!(text(r,"column").to_lowercase().as_str(),"done"|"完成"),"relation":relation,"updatedAt":r["updatedAt"]})),
                _=>{}
            }
        }
        recent(&mut experiments, 12);
        recent(&mut tasks, usize::MAX);
        tasks.sort_by_key(|v| v["done"] == true);
        tasks.truncate(12);
        papers.sort_by(|a, b| {
            text(b, "year")
                .cmp(text(a, "year"))
                .then(text(a, "title").cmp(text(b, "title")))
        });
        papers.truncate(12);
        Ok(
            json!({"target":reference(t),"title":row["title"],"backlinks":backlinks,"ideas":ideas,"evidences":evidences,"experiments":experiments,"papers":papers,"tasks":tasks,"loadedAt":now()}),
        )
    }
}
fn recent(rows: &mut Vec<Value>, cap: usize) {
    rows.sort_by(|a, b| {
        b["self"]
            .as_bool()
            .cmp(&a["self"].as_bool())
            .then(text(b, "updatedAt").cmp(text(a, "updatedAt")))
            .then(text(a, "id").cmp(text(b, "id")))
    });
    rows.truncate(cap);
}
pub(super) fn handle(d: &Domain, a: &Args, _: &str) -> Result<Value> {
    let pid = a.required_str("projectId")?;
    let target = (a.required_str("entityType")?, a.required_str("entityId")?);
    if !matches!(
        target.0.as_str(),
        "note" | "paper" | "idea" | "experiment" | "run" | "task" | "db_record" | "evidence"
    ) {
        return Err(invalid("entityType"));
    }
    if !is_valid_id(&target.1) {
        return Err(invalid("entityId"));
    }
    let depth = a.opt_i64("depth")?.unwrap_or(1);
    if !(1..=2).contains(&depth) {
        return Err(invalid("depth"));
    }
    paired(d, &pid, |g, c, _| {
        let data = Data::load(d, &pid, g, c)?;
        let mut result = data.summary(&target)?;
        if a.opt_bool("includeGraph")?.unwrap_or(false) {
            result["graph"] = data.graph(&target, depth)
        }
        Ok(result)
    })
}
