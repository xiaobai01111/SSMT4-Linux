//! 只读取已核验的旧列；不根据现场表名、列名或任务 JSON 推断迁移语句。

use crate::server::{
    database::{DatabaseError, DatabaseResult, first_column},
    game_install::{manifest::valid_id, prefix_launcher::validate_exe, service::validate_recovery_parent},
    game_launch::profile,
    migoto::Options,
};
use rusqlite::{Connection, OptionalExtension, Statement, types::ToSqlOutput};
use std::{io, path::Path};

// 只报告稳定编号，不在诊断中输出冻结计划、路径或凭据。
fn reject_row(db: &Connection, query: &str, reason: &str) -> DatabaseResult<()> {
    if let Some(id) = db.query_row(query, [], first_column::<i64>).optional()? {
        return Err(DatabaseError::new("不能从元数据重建业务库", format!("{reason}（编号 {id}）；请先使用匹配的旧版完成处理")));
    }
    Ok(())
}

pub(super) fn reject_pending(db: &Connection, version: usize) -> DatabaseResult<()> {
    reject_game_tasks(db)?;
    // 无人能从这些表的一小段状态重建原工人的完整输入；不能只遗漏待办行。
    for (query, reason) in [
        ("SELECT job_id FROM main.remote_mod_jobs LIMIT 1", "存在未完成的远程 Mod 下载"),
        ("SELECT job_id FROM main.game_removals LIMIT 1", "存在未完成的游戏卸载"),
        ("SELECT job_id FROM main.game_retirements WHERE done=0 LIMIT 1", "存在未完成的游戏任务退役"),
        ("SELECT job_id FROM main.sophon_candidates LIMIT 1", "存在未结束的 Sophon 文件校验"),
        ("SELECT job_id FROM main.game_installed_metadata WHERE stage_name IS NOT NULL LIMIT 1", "存在未完成的安装元数据发布"),
        ("SELECT id FROM main.resource_ledger WHERE phase='initializing' LIMIT 1", "存在未结束的资源初始化"),
        (
            // 组件任务还可能只留下活动采样；有正式终态后旧采样才只是历史。
            "SELECT s.job_id FROM main.task_stages s WHERE NOT EXISTS
                (SELECT 1 FROM main.install_history h WHERE h.job_id=s.job_id) LIMIT 1",
            "存在缺少终态回执的旧任务阶段",
        ),
        (
            // 当前宿主会处理 running；不让重建使它误以为本轮拥有旧工序。
            "SELECT run_id FROM main.game_maintenance_runs WHERE CASE WHEN json_valid(report)
                THEN coalesce(json_extract(report,'$.phase'),'') NOT IN ('complete','failed','interrupted') ELSE 1 END LIMIT 1",
            "存在未完成或未能核验的游戏维护任务",
        ),
    ] {
        reject_row(db, query, reason)?;
    }
    if version >= 4 {
        validate_installers(db)?;
    }
    Ok(())
}

fn reject_game_tasks(db: &Connection) -> DatabaseResult<()> {
    // 父任务已结算且退役已完成才能保留其反重放凭据；旧日志隔离也不能带入新宿主。
    reject_row(
        db,
        "SELECT t.job_id FROM main.game_tasks t
         WHERE t.legacy_stage IS NOT NULL
            OR json_type(t.record,'$.settled') IS NOT 'true'
            OR coalesce(json_extract(t.record,'$.phase'),'') NOT IN ('complete','cancelled','failed')
            OR NOT EXISTS(SELECT 1 FROM main.install_history h WHERE h.job_id=t.job_id AND h.kind='game'
                AND h.phase=json_extract(t.record,'$.phase') AND h.release_id=json_extract(t.record,'$.game_id')
                AND h.display_name=json_extract(t.record,'$.folder') AND h.total_bytes IS json_extract(t.record,'$.total')
                AND h.error IS json_extract(t.record,'$.error'))
            OR (json_extract(t.record,'$.phase')='complete' AND NOT EXISTS
                (SELECT 1 FROM main.game_retirements r WHERE r.job_id=t.job_id AND r.done=1))
         LIMIT 1",
        "存在未结算、未退役或类型不兼容的旧游戏任务",
    )?;
    // SQL 先查原结算边界，真实记录解析器再拒绝不能交给当前宿主的旧任务类型。
    let mut parents = db.prepare("SELECT job_id,record FROM main.game_tasks")?;
    let mut rows = parents.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let text = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        validate_recovery_parent(id, text)
            .map_err(|_| DatabaseError::new("不能迁出旧游戏任务", format!("编号 {id} 的记录类型不兼容或未能核验")))?;
    }
    Ok(())
}

fn validate_installers(db: &Connection) -> DatabaseResult<()> {
    // 此表从 V4 才存在；NULL 阶段说明下载引擎仍可处理原任务。
    reject_row(db, "SELECT job_id FROM main.launcher_installer_jobs WHERE phase IS NULL LIMIT 1", "存在未完成的旧启动器安装包下载")?;
    let mut stmt = db.prepare("SELECT job_id,filename FROM main.launcher_installer_jobs")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let name = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        let invalid = || DatabaseError::new("不能迁出旧启动器安装包回执", format!("编号 {id} 的文件名不受支持"));
        // 终态文件名也会用于历史详情的目标定位，不能携带另一个目录。
        if name.contains('/') {
            return Err(invalid());
        }
        validate_exe(name).map_err(|_| invalid())?;
    }
    Ok(())
}

fn invalid_personal(table: &str) -> DatabaseError {
    // 验证失败时只报告表的角色，避免类型错误的上下文泄露私有配置。
    DatabaseError::new("不能迁出旧个人设置", format!("{table} 内有无法验证的业务标识或设置"))
}

fn validate_proton_paths(db: &Connection) -> DatabaseResult<()> {
    // 只迁出注册值，不探查外部磁盘；拔掉外盘不会使注册失效。
    let mut imports = db.prepare("SELECT path FROM main.proton_imports")?;
    let mut rows = imports.query([])?;
    while let Some(row) = rows.next()? {
        let path = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        if path.contains('\0') || !Path::new(path).is_absolute() {
            return Err(invalid_personal("proton_imports"));
        }
    }
    Ok(())
}

// 判断可用性时共用当前业务解析；保存时仍保留原 JSON 和凭据，不落盘公开投影。
fn validate_personal(db: &Connection) -> DatabaseResult<()> {
    validate_proton_paths(db)?;
    validate_settings(db, ("game_launch_profiles", "game_id,profile"), |text| profile::recovery_parse(text).map(drop))?;
    validate_settings(db, ("migoto_importer_options", "importer_id,options"), |text| Options::recovery_parse(text).map(drop))
}

fn validate_settings(db: &Connection, (table, columns): (&str, &str), validate: impl Fn(&str) -> io::Result<()>) -> DatabaseResult<()> {
    let mut stmt = db.prepare(&format!("SELECT {columns} FROM main.{table}"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let text = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        // 业务键用于后续可信元数据逐项匹配，JSON 可读并不意味着键可用。
        if !valid_id(id) {
            return Err(invalid_personal(table));
        }
        validate(text).map_err(|_| invalid_personal(table))?;
    }
    Ok(())
}

// 按外键依赖固定顺序迁出：回执在可见索引、重试关系和退役明细之前写入。
const SHARED: &[(&str, &str)] = &[
    ("proton_imports", "path"),
    // 初始化账本和资源值决定是否可再次播种；不能以新库默认状态替代。
    ("resource_ledger", "id,phase,seed_games"),
    (
        "managed_installations",
        "kind,release_id,family_id,family_name,version,arch,family_dir,version_dir,install_job,package_type,receipt_defaults",
    ),
    ("cache", "key,value,expires_at"),
    ("game_resources", "id,folder,name,config_version,catalog,icon,background,channels,default_channel,default_quality,revision"),
    // 长期发布凭据和已终止的维护回执不是可从下载历史重放的派工计划。
    ("game_maintenance_runs", "run_id,game,job_id,revision,report,updated_ms"),
    (
        "game_installed_metadata",
        "job_id,plan_sha256,plan_bytes,plan_path,integrity_sha256,integrity_bytes,integrity_path,cache_id,stage_name",
    ),
    ("game_media_snapshots", "job_id,task_identity,plan_sha256,integrity_sha256,ended_seconds,ended_nanos,wizard_lock"),
    (
        "game_media_receipts",
        "job_id,path,member_id,base_identity,parent_identity,device,inode,byte_length,modified_seconds,modified_nanos,setup_sha256",
    ),
    ("game_retirements", "job_id,done,stage_name,stage_id"),
    ("game_retirement_files", "job_id,member,parent,name,stamp"),
    // 个人设置原值独立于安装代次，档案删减的凭据不应覆盖现场值。
    ("game_launch_profiles", "game_id,profile"),
    ("migoto_importer_options", "importer_id,options"),
    // 结算、可见性和阶段分开复制，清空过的条目不能自动回到下载中心。
    ("install_history", "job_id,kind,release_id,phase,display_name,total_bytes,error"),
    ("visible_install_history", "job_id"),
    ("component_job_retries", "failed_job,retry_job"),
    ("task_stages", "sequence,job_id,phase,stage,started_ms,updated_ms,received,total,progress,error"),
];

pub(super) fn carry(source: &Connection, target: &Connection, version: usize) -> DatabaseResult<()> {
    validate_personal(source)?;
    let transfer = Transfer { source, target };
    for &table in SHARED {
        transfer.table(table)?;
    }
    transfer.game(version)?;
    transfer.singletons(version)?;
    if version >= 4 {
        transfer.installers()?;
    }
    Ok(())
}

// 迁出始终借用已固定的原库快照和候选写事务，不能在逐表循环中重新打开任一端。
struct Transfer<'a> {
    source: &'a Connection,
    target: &'a Connection,
}

impl Transfer<'_> {
    fn game(&self, version: usize) -> DatabaseResult<()> {
        // 合法的 V1、V2 没有启动器配置列，使用当前表的 NULL 表达原值缺省。
        let columns =
            "game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256,body_id,migrated_body_id,required_launcher";
        let columns_with_launcher;
        let columns = if version >= 3 {
            columns_with_launcher = format!("{columns},prefix_launcher");
            &columns_with_launcher
        } else {
            columns
        };
        self.table(("game_installations", columns))?;
        self.table(("game_installation_proofs", "job_id"))?;
        // 通过已核对的结算和退役证明后，父记录仅作为反重放屏障迁出。
        let task_cols = "job_id,record,updated_ns,legacy_mark,legacy_stage,kind";
        let tasks = "SELECT job_id,record,updated_ns,legacy_mark,legacy_stage,'game' FROM main.game_tasks";
        self.copy(("download_tasks", task_cols), tasks)
    }

    fn singletons(&self, version: usize) -> DatabaseResult<()> {
        // 单例默认值只属于新注册；已有值完整保留，包括用户清空历史的代次。
        self.target.execute_batch("DELETE FROM main.download_history_state; DELETE FROM main.migoto_global;")?;
        self.table(("download_history_state", "singleton,revision"))?;
        self.table(("migoto_global", "id,enabled"))?;
        // V1 没有引导状态这一概念；保留当前基线的默认值。
        if version >= 2 {
            self.target.execute_batch("DELETE FROM main.ui_onboarding")?;
            self.table(("ui_onboarding", "singleton,status"))?;
        }
        Ok(())
    }

    fn installers(&self) -> DatabaseResult<()> {
        // V4 单独保存的终态并入公共回执，不创建同一任务号的活动项。
        self.copy(
            ("install_history", "job_id,kind,release_id,phase,display_name,total_bytes,error"),
            "SELECT job_id,'launcher_installer',release_id,phase,filename,size,error FROM main.launcher_installer_jobs",
        )?;
        self.copy(("visible_install_history", "job_id"), "SELECT job_id FROM main.launcher_installer_jobs WHERE hidden=0")?;
        // 老行有最终字节数却没有时钟；0 保留「未知」，不能使用重建时间。
        self.copy(
            ("task_stages", "job_id,phase,stage,started_ms,updated_ms,received,total,error"),
            "SELECT job_id,phase,'',0,0,received,size,error FROM main.launcher_installer_jobs ORDER BY job_id",
        )
    }

    fn table(&self, (table, columns): (&str, &str)) -> DatabaseResult<()> {
        self.copy((table, columns), &format!("SELECT {columns} FROM main.{table}"))
    }

    fn copy(&self, (table, columns): (&str, &str), select: &str) -> DatabaseResult<()> {
        // 标识来自固定投影而非现场 SQL，发生冲突须终止而不是覆盖合法回执。
        let failure = |error| DatabaseError::new(format!("迁出旧数据到 {table}"), error);
        let mut from = self.source.prepare(select).map_err(failure)?;
        let placeholders = "?,".repeat(from.column_count());
        let sql = format!("INSERT INTO main.{table}({columns}) VALUES({})", placeholders.trim_end_matches(','));
        let mut into = self.target.prepare(&sql).map_err(failure)?;
        write_rows(&mut from, &mut into).map_err(failure)
    }
}

fn write_rows(from: &mut Statement<'_>, into: &mut Statement<'_>) -> rusqlite::Result<()> {
    let width = from.column_count();
    let mut rows = from.query([])?;
    while let Some(row) = rows.next()? {
        for col in 0..width {
            // SQLite 值按原类型绑定，不能经 JSON 或字符串丢失大整数与二进制身份。
            into.raw_bind_parameter(col + 1, ToSqlOutput::Borrowed(row.get_ref(col)?))?;
        }
        into.raw_execute()?;
    }
    Ok(())
}
