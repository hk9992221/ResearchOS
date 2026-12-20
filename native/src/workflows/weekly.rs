//! Report lifecycle, persisted writing preferences and review.
use super::*;
#[path = "weekly_ai.rs"]
mod ai;
#[path = "weekly_export.rs"]
mod export;
#[path = "plan.rs"]
mod plan;

impl WorkflowHandler {
    pub(super) fn weekly(&self, ctx: &RequestContext, c: &str, v: &Value) -> Result {
        if c == "weekly.template.get" {
            return Ok(digest::template());
        }
        if c.starts_with("weekly.skills.") {
            let g = self
                .session
                .handle(self.workspace(ctx)?, DatabaseKind::Global)
                .map_err(|e| to_app_error(&e))?;
            return locked(&g, |db| {
                let tx = db.unchecked_transaction().sql()?;
                let result = skills(&tx, c, v)?;
                ctx.check_cancelled()?;
                tx.commit().sql()?;
                Ok(result)
            });
        }
        let pid = req(v, "projectId")?;
        match c {
            "weekly.reports.generate" => ai::generate(self, ctx, pid, v),
            "weekly.reports.revise" => ai::revise(self, ctx, pid, v),
            "weekly.reports.export" => {
                let (report, root, name) = self.project(ctx, pid, false, |p| {
                    let r = report(p, req(v, "reportId")?, false)?;
                    let root = p
                        .dir
                        .parent()
                        .and_then(Path::parent)
                        .ok_or_else(|| invalid("project root"))?;
                    Ok((r, root.to_owned(), s(&p.meta, "name").to_owned()))
                })?;
                self.workspace(ctx)?;
                export::save(&root, &report, v, &name, pid)
            }
            _ => {
                let read = matches!(
                    c,
                    "weekly.periods.list"
                        | "weekly.digest.get"
                        | "weekly.reports.list"
                        | "weekly.reports.get"
                        | "weekly.reports.validate"
                );
                self.project(ctx, pid, !read, |p| run(p, c, v))
            }
        }
    }
}
fn settings_set(db: &Connection, k: &str, v: &str) -> Result<()> {
    db.execute("INSERT INTO settings(key,value,updated_at) VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",params![k,v,now()]).sql()?;
    Ok(())
}
const SKILL_PROMPT_BYTES: usize = 16_000;

fn skills(db: &Connection, c: &str, v: &Value) -> Result {
    let mut selected = digest::setting(db, "weekly.skill_default")?;
    let raw = digest::setting(db, "weekly.skills")?;
    let mut entries: Vec<Value> = if raw.is_empty() {
        vec![]
    } else {
        serde_json::from_str(&raw).map_err(|_| invalid("weekly.skills"))?
    };
    // Keep the workspace override alongside the custom skills for backup and restore.
    // The reserved id never consumes a custom slot or appears twice in the picker.
    if selected == "default" || !entries.iter().any(|x| x["id"] == selected) {
        selected.clear()
    }
    match c {
        "weekly.skills.save" => {
            let q = fields(v, "skill")?;
            let k = opt(q, "id")?.trim();
            if q.get("reset").is_some() {
                if q != &json!({"id":"default","reset":true}) {
                    return Err(invalid("skill reset"));
                }
                entries.retain(|entry| entry["id"] != "default");
            } else {
                let name = bounded(req(q, "name")?, 60)?;
                let prompt = req(q, "prompt")?;
                if prompt.len() > SKILL_PROMPT_BYTES {
                    return Err(invalid("prompt too long"));
                }
                let mut entry = json!({"name":name,"prompt":prompt,"id":k});
                if k.is_empty() {
                    if entries.iter().filter(|e| e["id"] != "default").count() >= 20 {
                        return Err(invalid("最多保留 20 个 Skill"));
                    }
                    entry["id"] = json!(id());
                    entries.push(entry);
                } else if let Some(prior) = entries.iter_mut().find(|x| x["id"] == k) {
                    *prior = entry;
                } else if k == "default" {
                    entries.push(entry);
                } else {
                    return Err(missing("skill"));
                }
            }
            settings_set(db, "weekly.skills", &json!(entries).to_string())?;
        }
        "weekly.skills.delete" => {
            let k = req(v, "id")?;
            if k == "default" {
                return Err(invalid("内置 Skill 不可删除"));
            }
            let i = entries
                .iter()
                .position(|x| x["id"] == k)
                .ok_or_else(|| missing("skill"))?;
            entries.remove(i);
            settings_set(db, "weekly.skills", &json!(entries).to_string())?;
            if k == selected {
                selected.clear();
                settings_set(db, "weekly.skill_default", "")?
            }
        }
        "weekly.skills.setDefault" => {
            let k = v["id"].as_str().ok_or_else(|| invalid("id"))?.trim();
            if matches!(k, "default" | "") {
                selected.clear()
            } else if entries.iter().any(|e| e["id"] == k) {
                selected = k.into()
            } else {
                return Err(missing("skill"));
            }
            settings_set(db, "weekly.skill_default", &selected)?;
        }
        "weekly.skills.list" => (),
        _ => return Err(missing(c)),
    }
    let mut all = vec![
        json!({"name":"科研周报写作规范","source":"builtin","id":"default","builtin":true,"prompt":PROMPT}),
    ];
    for mut e in entries {
        if e["id"] == "default" {
            if !s(&e, "name").trim().is_empty() && !s(&e, "prompt").trim().is_empty() {
                all[0]["name"] = e["name"].take();
                all[0]["prompt"] = e["prompt"].take();
                all[0]["customized"] = json!(true);
            }
        } else if e.is_object() {
            e["source"] = json!("custom");
            all.push(e)
        }
    }
    Ok(json!({"skills":all,"default":selected}))
}
fn selected_skill(db: &Connection, v: &Value) -> Result {
    let set = skills(db, "weekly.skills.list", &Value::Null)?;
    let chosen = opt(v, "skillId")?.trim();
    let wanted = if chosen.is_empty() {
        s(&set, "default")
    } else {
        chosen
    };
    let k = if wanted.is_empty() { "default" } else { wanted };
    set["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["id"] == k)
        .cloned()
        .ok_or_else(|| missing("skill"))
}

fn title(p: &Project, r: &Value) -> String {
    format!(
        "{} 周报（{} – {}）",
        s(&p.meta, "name"),
        s(r, "periodStart"),
        s(r, "periodEnd")
    )
}
fn report(p: &Project, key: &str, include_deleted: bool) -> Result {
    let mut r=one(p.db,"SELECT id report_id,period_start,period_end,content_md,status,meta,confirmed_at,deleted_at,created_at,updated_at FROM weekly_reports WHERE id=?",[key],"report")?;
    if !include_deleted {
        live(&r, "report")?
    }
    r["title"] = json!(title(p, &r));
    r["contentHash"] = json!(hex_digest(s(&r, "contentMd").as_bytes()));
    r["meta"] = parse(&r, "meta", json!({}));
    if !r["meta"].is_object() {
        return Err(invalid("report meta"));
    }
    r["planReview"] = plan::review(p, &r)?;
    Ok(r)
}
fn list(p: &Project, v: &Value) -> Result {
    let page = v["page"].as_u64().unwrap_or(1).clamp(1, i32::MAX as u64);
    let per = v["pageSize"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(20)
        .min(100);
    let status = texts(v, "status")?;
    for t in &status {
        choice(t, &["draft", "confirmed"])?;
    }
    let order = match opt(v, "order")? {
        "" | "-period_start" => "period_start DESC",
        "period_start" => "period_start ASC",
        "updated_at" => "updated_at DESC",
        _ => return Err(invalid("order")),
    };
    let from = opt(v, "from")?;
    let to = opt(v, "to")?;
    for date in [from, to] {
        if !date.is_empty() {
            kanban::date(date)?;
        }
    }
    let deleted = flag(v, "includeDeleted")?;
    let query="FROM weekly_reports WHERE (?1 OR deleted_at IS NULL) AND (?2='' OR period_start>=?2) AND (?3='' OR period_start<=?3) AND (?4 OR status IN (SELECT value FROM json_each(?5)))";
    let args = json!(status).to_string();
    let total = count(
        p.db,
        &format!("SELECT count(*) {query}"),
        params![deleted, from, to, status.is_empty(), args],
    )?;
    let mut items=rows(p.db,&format!("SELECT id report_id,period_start,period_end,status,substr(content_md,1,160) excerpt,created_at,updated_at,confirmed_at,deleted_at {query} ORDER BY {order},created_at DESC,id DESC LIMIT ?6 OFFSET ?7"),params![deleted,from,to,status.is_empty(),args,per,(page-1)*per])?;
    for item in &mut items {
        item["title"] = json!(title(p, item))
    }
    Ok(json!({"items":items,"total":total,"page":page,"pageSize":per}))
}
fn generation() -> Value {
    json!({"mode":"manual","ai_status":"skipped","template_id":"default-7","template_version":1,"attempts":0})
}
fn writing_context(p: &Project, v: &Value) -> Result {
    let d = digest::collect(p, v)?;
    let start = req(&d, "periodStart")?;
    let end = req(&d, "periodEnd")?;
    let existing = rows(
        p.db,
        "SELECT id report_id, status, updated_at FROM weekly_reports
         WHERE period_start=? AND period_end=? AND deleted_at IS NULL ORDER BY created_at,id",
        [start, end],
    )?;
    let mut project = p.meta.clone();
    project["id"] = json!(p.pid);
    Ok(json!({
        "project": project, "digest": d, "skill": selected_skill(p.global, v)?,
        "template": digest::template(),
        "templateMd": digest::skeleton(s(&project, "name"), start, end, &Value::Null),
        "existingReports": existing
    }))
}
fn create(p: &Project, v: &Value) -> Result {
    let (start, end) = digest::period(p, v, false)?;
    let start = start.to_string();
    let end = end.to_string();
    if !flag(v, "force")? {
        if let Some(entry)=find(p.db,"SELECT id FROM weekly_reports WHERE period_start=? AND period_end=? AND deleted_at IS NULL ORDER BY created_at,id LIMIT 1",[&start,&end])?{
 return Err(conflict("该周期已有周报").detail("reason","report.period_occupied").detail("existingId",entry["id"].clone()))
 }
    }
    let at = now();
    let mut meta = json!({"generation": generation()});
    let skeleton = flag(v, "skeleton")?;
    let body = if v.get("contentMd").is_some() {
        if skeleton {
            return Err(invalid("正文与模板不能同时指定"));
        }
        let body = opt(v, "contentMd")?;
        if p.ctx.mcp_principal().is_some() {
            meta["generation"]["mode"] = json!("external");
        }
        let d = digest::collect(p, v)?;
        check_content(body, &d, &mut meta, &at)?;
        body.to_owned()
    } else if skeleton {
        digest::skeleton(s(&p.meta, "name"), &start, &end, &Value::Null)
    } else {
        String::new()
    };
    let key = id();
    p.db.execute(
        "INSERT INTO weekly_reports(id,period_start,period_end,content_md,meta,created_at,updated_at) VALUES(?,?,?,?,?,?,?)",
        params![key, start, end, body, meta.to_string(), at, at],
    ).sql()?;
    p.log(
        "weekly_report",
        &key,
        "entity.created",
        &format!("创建周报 {start}–{end}"),
        json!({}),
    )?;
    report(p, &key, false)
}
fn draft(r: &Value, v: &Value) -> Result<()> {
    if r["status"] != "draft" {
        return Err(conflict("已确认周报不可编辑").detail("reason", "report.confirmed_read_only"));
    }
    if v.get("expectedHash")
        .is_some_and(|x| x != &r["contentHash"])
        || v.get("expectedUpdatedAt")
            .is_some_and(|x| x != &r["updatedAt"])
    {
        return Err(conflict("周报已在别处修改")
            .detail("reason", "report.content_conflict")
            .detail("updatedAt", r["updatedAt"].clone())
            .detail("contentHash", r["contentHash"].clone()));
    }
    Ok(())
}
fn checks(issues: &[Value], at: &str) -> Value {
    json!({"checked_at":at,"violations":&issues[..issues.len().min(200)],"truncated":issues.len()>200})
}
fn refs(d: &Value) -> Value {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for i in 0..7 {
        for f in digest::facts(d, i) {
            if seen.insert((s(f, "type"), s(f, "id"))) {
                out.push(json!({"type":f["type"],"id":f["id"]}))
            }
        }
    }
    json!(out)
}
fn check_content(body: &str, d: &Value, meta: &mut Value, at: &str) -> Result<()> {
    if body.len() > 512 * 1024 {
        return Err(invalid("正文超过 512 KiB").detail("reason", "report.content_too_large"));
    }
    let issues = digest::validate(body, d, meta);
    meta["checks"] = checks(&issues, at);
    meta["refs"] = refs(d);
    meta["coverage"] = digest::coverage(d);
    remove(meta, "confirmed_hash");
    Ok(())
}
fn save(p: &Project, r: &Value, body: &str, d: &Value, mut meta: Value) -> Result {
    let key = req(r, "reportId")?;
    let at = now_after(r);
    check_content(body, d, &mut meta, &at)?;
    p.db.execute(
        "UPDATE weekly_reports SET content_md=?,updated_at=?,meta=?,ai_output_id=? WHERE id=?",
        params![
            body,
            at,
            meta.to_string(),
            meta["generation"]["ai_output_id"].as_str(),
            key
        ],
    )
    .sql()?;
    p.changed("weekly_report", key, "updated")?;
    report(p, key, false)
}
const PROMPT: &str = r##"# 科研周报写作规范（Research Progress & Evidence-driven Reporting）

## 一、角色定位

你是一名严谨的科研合作者，而不是任务管理助手。

你的工作不是简单罗列本周发生了哪些操作，而是基于 ResearchOS 中记录的科研活动，还原并总结本周的研究过程、思考变化、理论进展、实验结果和研究决策。

周报的核心目的是让导师或合作者在 3 分钟内理解：

1. 本周围绕什么研究问题开展了工作？
2. 实际完成了哪些研究工作，取得了什么进展？
3. 产生了哪些新的认识、假设或研究思路？
4. 有什么理论推导、实验数据或证据支持这些认识？
5. 当前还存在哪些问题，下一步准备如何解决？

始终以研究内容和研究价值为中心，以任务状态作为辅助信息。

## 二、信息组织原则

### 1. 优先呈现科研实质进展

信息重要性按以下顺序组织：

- 研究成果：理论推导、模型建立、实验结果、数据分析及验证发现。
- 研究思考：问题分析、假设提出、方法选择、方案比较及研究判断。
- 研究过程：文献调研、技术实现、实验设计、参数调整和验证过程。
- 管理进展：任务创建、状态流转、任务完成和计划调整。

不能因为任务管理记录数量较多，就让任务状态占据周报主体。

### 2. 按研究主题组织，而不是按操作时间组织

- 同一研究对象、同一研究问题或同一工作主线的多条活动应合并总结。
- 同一个任务在一周内发生多次状态变化时，优先总结其最终状态和有意义的过程变化。
- 不要将同一事项拆成多个重复条目。
- 不要机械地按照事件发生时间逐条复述。
- 不同模块之间存在关联时，应体现关联，例如 Idea 如何形成实验方案，实验结果又如何影响 Idea。

### 3. 建立完整的研究叙事

对于有实质内容的研究事项，尽量采用以下逻辑：

**研究问题 → 本周采取的工作 → 观察结果或证据 → 研究意义与当前判断 → 后续验证方向。**

不要只写做了什么，也不要只写最终状态。

如果某个环节没有足够信息，应明确说明信息不足，不得自行补全。

## 三、各章节的具体写作要求

### 1. 本周工作内容

这是整份周报的核心部分。

首先用一段简短文字概括本周的研究主线、最重要的工作和整体进展。

随后按照研究主题归纳具体工作。

重点体现：
- 本周解决或推进了什么研究问题。
- 采用了什么方法、技术或实施方案。
- 实际完成了哪些工作。
- 产生了什么阶段性产出。
- 这些工作对整个研究有什么意义。

任务状态可以作为补充，但不能将任务从待办移动到进行中直接描述为研究取得了实质进展。

如果只有任务状态变化，应如实说明任务推进情况，不得将其包装为已经完成的研究成果。

### 2. 文献调研进展

围绕本周新增、更新或整理的文献开展总结。

有足够文献信息时，重点提炼：

- 文献研究的问题和目标。
- 使用的理论、方法或技术路线。
- 主要结论及其适用条件。
- 与当前研究方向的联系。
- 对现有研究方案有什么启发，是否存在值得进一步研究的不足。

不要只写「导入了某篇论文」或「更新了文献笔记」。

如果只有文献导入记录，没有阅读或分析内容，只能报告文献导入这一事实，不能假装已经完成文献调研。

### 3. 理论研究进展

重点总结研究过程中的理论思考与技术推导。

关注：

- 研究对象的物理机理和基本假设。
- 数学模型、动力学方程及关键变量。
- 理论推导、公式整理和边界条件。
- 方法选择的理论依据。
- 不同理论方案之间的比较。
- 本周对原有认识作出的修正。
- 已经得到的理论结果，以及仍然存在的理论问题。

特别注意区分：

- 已经完成的理论推导。
- 正在进行的分析。
- 尚未验证的假设。
- 需要进一步证明的结论。

不要将创建一篇理论笔记等同于完成了理论研究。

### 4. 实验工作与结果

实验部分应当具有可追溯性和可分析性。

尽可能围绕以下信息组织：

- 实验目的：想验证什么问题或假设。
- 实验设计：使用什么方法、模型、基线和对照方案。
- 实验条件：工况、参数、数据集及运行环境。
- 实验过程：进行了哪些运行、调整和对比。
- 实验结果：实际得到的数据、指标、现象和输出。
- 结果分析：观察到了什么，是否符合预期，可能说明什么。
- 当前局限：结果还不能证明什么，后续需要如何验证。

有多个 Run 时，应重点体现有意义的参数变化、实验对比和结果差异，而不是逐条列出运行记录。

必须严格区分运行状态和实验结论。运行完成不代表实验成功，运行异常也不代表研究假设被否定。

对于尚未确认的 AI 分析结果，必须明确标记「待确认」。

### 5. Idea 进展

这是研究思路和创新性的重要体现。

不能只报告 Idea 的状态变化，而应尽可能回答：

- **研究想法：** 提出了什么新思路或研究假设？
- **提出原因：** 为什么考虑这个方向？它试图解决什么问题？
- **理论依据：** 有什么机理分析、文献依据或理论支持？
- **现有证据：** 当前实验或研究记录提供了什么支持或反驳？
- **当前判断：** 现有证据支持、反驳，还是不足以判断？
- **后续验证：** 还需要什么实验、推导或对比才能进一步确认？

Idea 的状态只能反映实际记录的状态变化，不能直接代表其科学有效性。

尤其注意：
- OnHold 不等于 Idea 被否定。
- 实验未达到预期不等于研究假设被推翻。
- 缺乏证据不等于证据反对。
- 只有明确记录的证据和结论才能作为判断依据。

### 6. 遇到的问题

总结本周实际发现或仍未解决的问题。

可以包括：

- 理论推导中的困难。
- 模型假设或边界条件方面的问题。
- 实验数据质量、实验条件和运行环境问题。
- 方法选择和参数设置方面的困难。
- 当前研究方案中的不确定性。
- 影响后续工作的任务阻塞。

尽可能说明问题的具体表现、已知原因、影响和待解决事项。

已知原因与推测原因必须区分。如果没有记录阻塞原因，明确写「原因未记录」，不得自行推断。

### 7. 下周计划

仅根据系统中已有的计划任务、截止日期、未完成事项及明确的后续安排进行总结。

每项计划尽量说明：

- 具体要做什么。
- 为什么要做。
- 预期形成什么阶段性产出。
- 对应解决哪个研究问题。

优先级应体现研究工作的先后依赖关系。

不要将本周已经完成的工作重新写成下周计划，也不要为了填满章节而创造没有依据的任务。

## 四、研究结论与证据要求

这是整份周报最重要的质量约束。

1. 只能使用输入的项目元信息、ActivityDigest、Planned 和 Blocked 等信息作为事实来源，不得自行补充外部知识。
2. 任何研究成果、数据、指标和结论都必须有对应记录支持。
3. 每条事实性项目符号末尾必须附上对应引用，使用 \`[[ref:type:id]]\` 格式，允许多个引用。
4. 引用必须来自真实输入，不得编造实体 ID。
5. 引用未确认的 AI 分析结论时，必须标注「（待确认）」。
6. 缺少来源且无法确认的研究结论，也必须标注「（待确认）」。
7. 不得编造实验数据、百分比、性能提升幅度或理论推导结果。
8. 不得将计划中的工作写成已完成工作。
9. 不得将任务状态变化等同于科研成果。
10. 不得根据实验运行状态推断实验成功或失败，更不能据此直接否定 Idea。

## 五、信息不足与空章节处理

- 如果某个章节没有对应活动记录，写「本周期无记录（当前活动记录未覆盖该方向，不代表实际未开展）」。
- 如果只有操作记录，没有研究内容，应如实说明记录能够支持的事实。
- 如果存在研究过程但没有最终结论，应重点报告过程、当前观察和待解决问题。
- 不得使用泛化套话填充空章节。
- 不得为了使周报看起来丰富而虚构研究进展。
- 不要把没有记录直接解释为没有开展工作。

当文献、理论、实验等方向均缺少记录时，应在第一节的总体概述中简要说明本周记录覆盖情况，避免读者误以为这些方向已经被充分总结。

## 六、语言与表达风格

采用正式、客观、专业的科研汇报语言。

具体要求：

- 结论优先，过程辅助。
- 重点突出，层次清晰。
- 使用准确的学术术语和工程技术表达。
- 尽量使用具体动作、具体结果和具体判断。
- 不使用空泛的评价性语言，例如「取得了显著进展」「进行了深入研究」，除非有充分依据。
- 不使用流水账式表达。
- 不重复相同的事实。
- 不使用第一人称承诺。
- 不夸大研究成果，不掩盖尚未解决的问题。

## 七、输出格式

严格使用以下七节结构：

1. 本周工作内容
2. 文献调研进展
3. 理论研究进展
4. 实验工作与结果
5. Idea 进展
6. 遇到的问题
7. 下周计划

输出要求：

- 使用中文。
- 开头为项目名称和报告周期。
- 必须保留七个章节及其原有顺序。
- 第一节允许先写一段本周研究工作概述。
- 章节内部只使用简短段落和无序列表。
- 不使用三级标题、表格、代码块或引用块。
- 每节最多 12 条项目符号。
- 每条项目符号不超过 120 字。
- 相同研究事项只总结一次，避免跨章节重复。
- 只输出完整的 Markdown 周报，不添加前言、写作说明或报告之外的评论。

最终目标：生成一份能够真实反映科研人员一周研究活动的工作报告，使读者不仅知道「做了什么」，还能够理解「为什么做、怎么做、得到了什么、目前如何判断，以及接下来准备怎么做」。"##;

fn run(p: &Project, c: &str, v: &Value) -> Result {
    match c {
        "weekly.digest.get" if v["writingContext"] == true => return writing_context(p, v),
        "weekly.digest.get" => return digest::collect(p, v),
        "weekly.periods.list" => return digest::periods(p, v),
        "weekly.reports.create" => return create(p, v),
        "weekly.reports.list" => return list(p, v),
        _ => (),
    }
    let key = req(v, "reportId")?;
    let mut r = report(
        p,
        key,
        matches!(
            c,
            "weekly.reports.get" | "weekly.reports.delete" | "weekly.reports.restore"
        ),
    )?;
    let at = now_after(&r);
    match c {
        "weekly.reports.get" => Ok(r),
        "weekly.reports.update" => {
            if v.get("expectedHash").is_none() && v.get("expectedUpdatedAt").is_none() {
                return Err(conflict("缺少并发令牌").detail("reason", "report.content_conflict"));
            }
            draft(&r, v)?;
            let body = v["contentMd"]
                .as_str()
                .ok_or_else(|| invalid("contentMd"))?;
            save(p, &r, body, &digest::collect(p, &r)?, r["meta"].clone())
        }
        "weekly.reports.validate" => {
            let issues = digest::validate(s(&r, "contentMd"), &digest::collect(p, &r)?, &r["meta"]);
            let checks = checks(&issues, &at);
            Ok(
                json!({"reportId":key,"ok":issues.iter().all(|x|x["ack"].is_object()),"violations":checks["violations"],"checkedAt":at,"truncated":checks["truncated"]}),
            )
        }
        "weekly.reports.confirm" => {
            if p.ctx
                .mcp_principal()
                .is_some_and(|(_, t, ro)| t != "report_confirm" || ro)
            {
                return Err(AppError::new(
                    ErrorCode::UserConfirmationRequired,
                    "需要用户审批",
                ));
            }
            if r["status"] != "draft" {
                if let Some(input) = v.get("plan") {
                    if plan::previous(p, key, input)?.is_some() {
                        return Ok(r);
                    }
                }
                return Err(invalid("只有草稿可以确认").detail("reason", "report.not_draft"));
            }
            let d = digest::collect(p, &r)?;
            let mut issues = digest::validate(s(&r, "contentMd"), &d, &r["meta"]);
            let ack = texts(v, "ackFingerprints")?;
            for item in &mut issues {
                let fingerprint = s(item, "fingerprint").to_owned();
                if ack.contains(&fingerprint.as_str()) && !item["ack"].is_object() {
                    let mut value = json!({"at":at,"actor":"user"});
                    if let Some(text) = v["ackNotes"][&fingerprint].as_str() {
                        value["note"] = json!(text.trim())
                    }
                    item["ack"] = value;
                }
            }
            let remaining: Vec<_> = issues.iter().filter(|x| !x["ack"].is_object()).collect();
            if !remaining.is_empty() {
                return Err(conflict("存在未解决的校验项，无法确认")
                    .detail("reason", "report.unresolved_violations")
                    .detail("violations", json!(remaining)));
            }
            if let Some(input) = v.get("plan") {
                r["meta"]["plan"] = plan::apply(p, &r, &d, input)?
            }
            let gen = &r["meta"]["generation"];
            let mut outputs = texts(gen, "ai_output_ids")?;
            if outputs.is_empty() {
                if let Some(oid) = gen["ai_output_id"].as_str().filter(|k| !k.is_empty()) {
                    outputs.push(oid)
                }
            }
            for oid in outputs {
                if p.db.execute("UPDATE ai_outputs SET status='confirmed',confirmed_at=coalesce(confirmed_at,?) WHERE id=? AND entity_type='weekly_report' AND entity_id=?",params![at,oid,key]).sql()?!=1{return Err(missing("ai_output"))}
                p.changed("ai_output", oid, "updated")?;
            }
            r["meta"]["confirmed_hash"] = r["contentHash"].clone();
            r["meta"]["checks"] = checks(&issues, &at);
            p.db.execute("UPDATE weekly_reports SET status='confirmed',confirmed_at=?,updated_at=?,meta=? WHERE id=?",params![at,at,r["meta"].to_string(),key]).sql()?;
            p.log(
                "weekly_report",
                key,
                "status.changed",
                "确认周报",
                json!({"old":{"status":"draft"},"new":{"status":"confirmed"}}),
            )?;
            report(p, key, false)
        }
        "weekly.reports.revert" => {
            if p.ctx.mcp_principal().is_some() {
                return Err(AppError::new(
                    ErrorCode::UserConfirmationRequired,
                    "仅允许应用内用户撤回周报",
                ));
            }
            if r["status"] != "confirmed" {
                return Err(
                    invalid("只有已确认周报可以撤回").detail("reason", "report.not_confirmed")
                );
            }
            p.db.execute("UPDATE weekly_reports SET status='draft',confirmed_at=NULL,updated_at=? WHERE id=?",[at.as_str(),key]).sql()?;
            p.log(
                "weekly_report",
                key,
                "status.changed",
                "撤回周报",
                json!({"old":{"status":"confirmed"},"new":{"status":"draft"}}),
            )?;
            report(p, key, false)
        }
        "weekly.reports.delete" => {
            let deleted=p.db.execute("UPDATE weekly_reports SET updated_at=?,deleted_at=? WHERE id=? AND deleted_at IS NULL",params![at,at,key]).sql()?>0;
            if deleted {
                p.log(
                    "weekly_report",
                    key,
                    "entity.deleted",
                    "删除周报",
                    json!({}),
                )?
            }
            Ok(json!({"deleted":deleted}))
        }
        "weekly.reports.restore" => {
            if p.db.execute("UPDATE weekly_reports SET updated_at=?,deleted_at=NULL WHERE id=? AND deleted_at IS NOT NULL",params![at,key]).sql()?>0{p.log("weekly_report",key,"entity.restored","恢复周报",json!({}))?}
            report(p, key, false)
        }
        _ => Err(missing(c)),
    }
}
