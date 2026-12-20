use super::{catalog::doi, common::*, folders};
use std::collections::{BTreeMap, HashSet};
fn key(value: &str) -> String {
    value.trim().to_lowercase()
}
fn tags(list: Vec<String>) -> Result<BTreeMap<String, Value>> {
    let mut set = BTreeMap::new();
    for s in list {
        for tag in serde_json::from_str::<Vec<Value>>(&s).map_err(db)? {
            set.insert(key(text(&tag, "name")), tag);
        }
    }
    Ok(set)
}
pub(super) fn dispatch(l: &Literature, ch: &str, m: &Args) -> Result {
    let p = &required_id(m, "projectId")?;
    if ch == "literature.library.organization" {
        reject_unknown(m, &["projectId"], ch)?;
        return l.project_handle(p)?.with_app(|c|{
            let tags=tags(rows(c,"SELECT tags FROM paper_library WHERE project_id=? AND tags<>'[]'",[p],|r|r.get(0))?)?;
            let smart=rows(c,"SELECT id,name,filters FROM smart_folders ORDER BY name_key",[],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"filters":serde_json::from_str::<Value>(&r.get::<_,String>(2)?).unwrap_or_default()})))?;
            Ok(json!({"tags":tags.into_values().collect::<Vec<_>>(),"smartFolders":smart}))
        });
    }
    if ch == "literature.library.duplicates" {
        reject_unknown(m, &["projectId"], ch)?;
        let papers = l.pages(p, &json!({}))?;
        let mut groups = Vec::new();
        let mut seen = HashSet::new();
        for reason in ["doi", "hash", "title"] {
            let mut map = BTreeMap::<String, Vec<&Value>>::new();
            for paper in &papers {
                let value = match reason {
                    "doi" => doi(text(paper, "doi")).unwrap_or_default(),
                    "hash" => text(paper, "fileHash").to_owned(),
                    _ => key(text(paper, "title"))
                        .chars()
                        .filter(|c| c.is_alphanumeric())
                        .collect(),
                };
                if !value.is_empty() {
                    map.entry(value).or_default().push(paper)
                }
            }
            for group in map.into_values().filter(|g| g.len() > 1) {
                if seen.insert(group.iter().map(|v| text(v, "id")).collect::<Vec<_>>()) {
                    groups.push(json!({"reason":reason,"papers":group}))
                }
            }
        }
        return Ok(json!(groups));
    }
    l.write(p,|c|match ch{
        "literature.library.organize"=>{
            reject_unknown(m,&["projectId","paperIds","patch"],ch)?;
            let papers=ids(m,"paperIds")?;
            let patch=obj(arg(m,"patch")?,"patch")?;
            reject_unknown(patch,&["readingStatus","addTags","removeTags"],"patch")?;
            if papers.is_empty()||patch.is_empty(){return Err(bad("请选择要整理的文献和操作"))}
            let status=optional_string(patch,"readingStatus")?;
            if !matches!(status.as_deref(),None|Some("read"|"reading"|"unread"|"studied")){return Err(invalid("阅读状态无效","readingStatus"))}
            let remove=patch.get("removeTags").map(|v|super::string_array(v,"removeTags")).transpose()?.unwrap_or_default();
            let add=if patch.contains_key("addTags"){values(patch,"addTags")?}else{&[]};
            for id in &papers{
                linked(c,p,id)?;
                let mut tags=tags(rows(c,"SELECT tags FROM paper_library WHERE project_id=? AND paper_id=?",params![p,id],|r|r.get(0))?)?;
                for n in &remove{tags.remove(&key(n));}
                for v in add{
                    let name=text(v,"name").trim();let color=text(v,"color");
                    if name.is_empty()||color.is_empty(){return Err(invalid("标签名称和颜色不能为空","addTags"))}
                    tags.insert(key(name),json!({"name":name,"color":color}));
                }
                if tags.len()>100{return Err(bad("每篇文献最多使用 100 个标签"))}
                c.execute("INSERT INTO paper_library(project_id,paper_id,reading_status,tags) VALUES(?1,?2,COALESCE(?3,'unread'),?4) ON CONFLICT(project_id,paper_id) DO UPDATE SET tags=excluded.tags,reading_status=COALESCE(?3,reading_status)",params![p,id,status,json!(tags.into_values().collect::<Vec<_>>()).to_string()]).map_err(db)?;
            }
            Ok(json!({"count":papers.len()}))
        }
        "literature.library.saveSmart"=>{
            reject_unknown(m,&["projectId","name","filters"],ch)?;
            let n=required_string(m,"name")?;
            let n=folders::name(&n)?;
            let filters=arg(m,"filters")?;
            let _:super::literature::PaperFilters=serde_json::from_value(filters.clone()).map_err(|_|invalid("文献筛选条件无效","filters"))?;
            let parent=filters["folderId"].as_str();
            if let Some(id)=parent{folders::require(c,id)?;}
            let id=new_id();
            if c.execute("INSERT INTO smart_folders(id,name,name_key,folder_id,filters) VALUES(?,?,?,?,?) ON CONFLICT(name_key) DO NOTHING",params![id,n,key(n),parent,filters.to_string()]).map_err(db)?==0{return Err(conflict("智能文件夹已存在"))}
            Ok(json!({"id":id}))
        }
        "literature.library.deleteSmart"=>{
            reject_unknown(m,&["projectId","id"],ch)?;
            Ok(json!({"deleted":c.execute("DELETE FROM smart_folders WHERE id=?",[required_id(m,"id")?]).map_err(db)?>0}))
        }
        "literature.library.merge"=>{
            reject_unknown(m,&["projectId","primaryId","otherIds"],ch)?;
            let main=required_id(m,"primaryId")?;
            let rest=ids(m,"otherIds")?;
            if rest.is_empty()||rest.contains(&main){return Err(bad("请选择不同的版本"))}
            for id in rest.iter().chain([&main]){
                linked(c,p,id)?;
                if c.query_row("SELECT 1 FROM paper_versions WHERE project_id=? AND paper_id=?",params![p,id],|_|Ok(())).optional().map_err(db)?.is_some(){return Err(conflict("该文献已合并"))}
            }
            for id in &rest{
                c.execute("UPDATE paper_versions SET primary_id=? WHERE project_id=? AND primary_id=?",params![main,p,id]).map_err(db)?;
                c.execute("INSERT INTO paper_versions(project_id,paper_id,primary_id) VALUES(?,?,?)",params![p,id,main]).map_err(db)?;
            }
            Ok(json!({"count":rest.len()}))
        }
        "literature.library.unmerge"=>{
            reject_unknown(m,&["projectId","paperId"],ch)?;
            Ok(json!({"count":c.execute("DELETE FROM paper_versions WHERE project_id=? AND primary_id=?",params![p,required_id(m,"paperId")?]).map_err(db)?}))
        }
        _=>Err(bad("未注册的文献整理操作"))
    })
}
