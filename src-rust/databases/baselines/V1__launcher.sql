-- 启动器业务数据库的建库基线。Refinery 使用此文件的原文校验已初始化的库。
CREATE TABLE proton_imports (path TEXT PRIMARY KEY NOT NULL) STRICT;

-- 开发引导状态只反映用户明确提交的完成记录。
CREATE TABLE ui_onboarding (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    status TEXT NOT NULL CHECK (status IN ('started', 'completed'))
) STRICT;
INSERT INTO ui_onboarding (singleton, status) VALUES (1, 'started');

-- 丢失资源目录不会重新授权播种。发布候选原文和恢复凭据不属于这份登记。
CREATE TABLE resource_ledger (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    phase TEXT NOT NULL CHECK (phase IN ('initializing', 'ready', 'missing')),
    seed_games INTEGER NOT NULL DEFAULT 1 CHECK (seed_games IN (0, 1)),
    CHECK (phase <> 'missing' OR seed_games = 0)
) STRICT;

-- 一行代表一个已发布安装。申请安装、暂存身份和未完成的删除都不写入本表。
CREATE TABLE managed_installations (
    kind TEXT NOT NULL CHECK (kind IN ('proton', 'dxvk', 'vkd3d')),
    release_id TEXT NOT NULL CHECK (release_id <> ''),
    family_id TEXT,
    family_name TEXT NOT NULL CHECK (family_name <> ''),
    version TEXT NOT NULL CHECK (version <> ''),
    arch TEXT,
    family_dir TEXT NOT NULL CHECK (length(CAST(family_dir AS BLOB)) BETWEEN 1 AND 120
        AND family_dir NOT GLOB '.*' AND instr(family_dir, '/')=0 AND instr(family_dir, char(0))=0),
    version_dir TEXT NOT NULL CHECK (length(CAST(version_dir AS BLOB)) BETWEEN 1 AND 120
        AND version_dir NOT GLOB '.*' AND instr(version_dir, '/')=0 AND instr(version_dir, char(0))=0),
    install_job INTEGER,
    package_type TEXT NOT NULL CHECK (package_type IN ('binary', 'source', 'unknown')),
    -- 收据中原本为空的字段不能在身份检查时成为通配符。
    receipt_defaults INTEGER NOT NULL DEFAULT 0 CHECK (receipt_defaults BETWEEN 0 AND 7),
    PRIMARY KEY (kind, release_id),
    UNIQUE (kind, family_dir, version_dir)
) STRICT;

CREATE INDEX managed_installations_source ON managed_installations(kind, family_id) WHERE family_id IS NOT NULL;

-- 每个组件的远程清单和解析链接是同一个快照；过期时间使用 Unix 秒。
CREATE TABLE cache (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    expires_at INTEGER NOT NULL
) STRICT;

-- 游戏本体与可刷新重建的资料库没有外键；活动根可迁移，因此只保存相对位置。
CREATE TABLE game_installations (
    game_id TEXT PRIMARY KEY NOT NULL CHECK (game_id <> ''),
    job_id INTEGER NOT NULL UNIQUE CHECK (job_id > 0),
    folder TEXT NOT NULL CHECK (folder <> '' AND instr(folder,'/')=0 AND lower(folder)<>'prefix'),
    channel TEXT NOT NULL,
    quality TEXT NOT NULL,
    version TEXT NOT NULL CHECK (version <> ''),
    entry TEXT NOT NULL CHECK (entry <> ''),
    plan_sha256 TEXT NOT NULL CHECK (length(plan_sha256)=64 AND plan_sha256 NOT GLOB '*[^0-9a-f]*'),
    integrity_sha256 TEXT
    CHECK (integrity_sha256 IS NULL OR (length(integrity_sha256)=64 AND integrity_sha256 NOT GLOB '*[^0-9a-f]*')),
    body_id BLOB CHECK (body_id IS NULL OR length(body_id)=64),
    migrated_body_id BLOB CHECK (migrated_body_id IS NULL OR length(migrated_body_id)=64),
    required_launcher TEXT,
    prefix_launcher TEXT CHECK (prefix_launcher IS NULL OR json_valid(prefix_launcher))
) STRICT;

-- 卸载意图只在成功登记存在时有效；最终撤销登记时同事务消失，历史则永久保留。
CREATE TABLE game_removals (
    job_id INTEGER PRIMARY KEY REFERENCES game_installations(job_id) ON DELETE CASCADE,
    token TEXT NOT NULL CHECK (length(token)=32 AND token NOT GLOB '*[^0-9a-f]*'),
    parent_id BLOB NOT NULL CHECK (length(parent_id)=32),
    receipt_id BLOB NOT NULL CHECK (length(receipt_id)=32),
    body_id BLOB NOT NULL CHECK (length(body_id)=32),
    phase TEXT NOT NULL CHECK (phase IN ('prepared','detached','empty'))
) STRICT;

CREATE TABLE download_history_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 0)
) STRICT;
INSERT INTO download_history_state(singleton, revision) VALUES (1, 0);

CREATE TABLE game_resources (
    id TEXT PRIMARY KEY NOT NULL,
    folder TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    config_version ANY NOT NULL CHECK (typeof(config_version) IN ('integer', 'text')),
    catalog TEXT NOT NULL,
    icon TEXT NOT NULL,
    background TEXT NOT NULL,
    channels TEXT NOT NULL,
    default_channel TEXT NOT NULL,
    default_quality TEXT NOT NULL,
    revision TEXT NOT NULL
) STRICT;

-- 已验证文件只属于本次冻结计划和候选目录。终态登记同时释放临时检查点。
CREATE TABLE sophon_candidates (
    job_id INTEGER PRIMARY KEY, plan_sha TEXT NOT NULL, directory BLOB NOT NULL CHECK(length(directory)=16)
) STRICT;

CREATE TABLE sophon_files (
    job_id INTEGER NOT NULL REFERENCES sophon_candidates(job_id) ON DELETE CASCADE,
    path TEXT NOT NULL, stamp TEXT NOT NULL, digest BLOB NOT NULL CHECK(length(digest)=32),
    PRIMARY KEY(job_id,path)
) STRICT, WITHOUT ROWID;

-- 每次进入阶段保留一段独立记录。同阶段采样只更新本段，恢复执行不会授权重放向导。
CREATE TABLE task_stages (
    sequence INTEGER PRIMARY KEY, job_id INTEGER NOT NULL, phase TEXT NOT NULL, stage TEXT NOT NULL,
    started_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, received INTEGER, total INTEGER,
    progress TEXT, error TEXT
) STRICT;

CREATE INDEX task_stage_by_job ON task_stages(job_id,sequence DESC);

-- 一个安装代次可多次校验或应用规则，操作回执不能以安装号互相覆盖。
CREATE TABLE game_maintenance_runs (
    run_id INTEGER PRIMARY KEY, game TEXT NOT NULL, job_id INTEGER NOT NULL,
    revision TEXT NOT NULL, report TEXT NOT NULL, updated_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX game_maintenance_by_run ON game_maintenance_runs(game,run_id DESC);

-- 业务任务共享主键；游戏保留各阶段投影，安装包只登记原生下载器所需的身份。
CREATE TABLE download_tasks (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    record TEXT NOT NULL CHECK (json_valid(record) AND json_extract(record, '$.id') IS job_id),
    updated_ns INTEGER NOT NULL CHECK (updated_ns >= 0),
    legacy_mark TEXT CHECK (legacy_mark IS NULL OR json_valid(legacy_mark)),
    legacy_stage TEXT CHECK (legacy_stage IS NULL OR (legacy_mark IS NOT NULL AND json_valid(legacy_stage))),
    kind TEXT NOT NULL DEFAULT 'game'
) STRICT;
CREATE INDEX download_tasks_by_release ON download_tasks(kind,json_extract(record,'$.release_id'),job_id DESC)
    WHERE kind <> 'game';
CREATE INDEX download_tasks_by_kind ON download_tasks(kind,job_id) WHERE kind <> 'game';

-- 按原冻结和验收字节持久化；外置位置相对正式任务根，随数据迁移一起移动。
CREATE TABLE game_installed_metadata (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    plan_sha256 TEXT NOT NULL CHECK (length(plan_sha256)=64 AND plan_sha256 NOT GLOB '*[^0-9a-f]*'),
    plan_bytes BLOB CHECK (length(plan_bytes)<=10485760),
    plan_path TEXT CHECK (plan_path='cache/plan.json'),
    integrity_sha256 TEXT CHECK (length(integrity_sha256)=64 AND integrity_sha256 NOT GLOB '*[^0-9a-f]*'),
    integrity_bytes BLOB CHECK (length(integrity_bytes)<=10485760),
    integrity_path TEXT CHECK (integrity_path='cache/integrity.jsonl'),
    cache_id BLOB CHECK (length(cache_id)=16),
    stage_name TEXT,
    CHECK ((plan_bytes IS NULL) <> (plan_path IS NULL)),
    CHECK ((integrity_sha256 IS NOT NULL) = ((integrity_bytes IS NOT NULL) OR (integrity_path IS NOT NULL))),
    CHECK (integrity_bytes IS NULL OR integrity_path IS NULL),
    CHECK ((cache_id IS NOT NULL) = ((plan_path IS NOT NULL) OR (integrity_path IS NOT NULL))),
    CHECK (stage_name IS NULL OR cache_id IS NOT NULL)
) STRICT;

-- 成功归档标记和介质逐件归属独立于下载账本；卸载或清空可见历史不撤销该证明。
CREATE TABLE game_media_snapshots (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    task_identity BLOB NOT NULL CHECK (length(task_identity)=16),
    plan_sha256 TEXT NOT NULL CHECK (length(plan_sha256)=64 AND plan_sha256 NOT GLOB '*[^0-9a-f]*'),
    integrity_sha256 TEXT CHECK (length(integrity_sha256)=64 AND integrity_sha256 NOT GLOB '*[^0-9a-f]*'),
    ended_seconds INTEGER NOT NULL,
    ended_nanos INTEGER NOT NULL CHECK (ended_nanos BETWEEN -999999999 AND 999999999),
    wizard_lock BLOB CHECK (length(wizard_lock)=16)
) STRICT;

-- 每个叶只存固定身份和相对定位。归属不依赖 URL、重试日志或整个冻结计划。
CREATE TABLE game_media_receipts (
    job_id INTEGER NOT NULL REFERENCES game_media_snapshots(job_id),
    path TEXT NOT NULL CHECK (path <> ''),
    member_id INTEGER CHECK (member_id > job_id),
    base_identity BLOB NOT NULL CHECK (length(base_identity)=16),
    parent_identity BLOB NOT NULL CHECK (length(parent_identity)=16),
    device INTEGER NOT NULL,
    inode INTEGER NOT NULL,
    byte_length INTEGER NOT NULL CHECK (byte_length >= 0),
    modified_seconds INTEGER NOT NULL,
    modified_nanos INTEGER NOT NULL CHECK (modified_nanos BETWEEN 0 AND 999999999),
    setup_sha256 BLOB CHECK (length(setup_sha256)=32),
    CHECK ((member_id IS NULL) = (setup_sha256 IS NOT NULL)),
    PRIMARY KEY (job_id, path)
) STRICT, WITHOUT ROWID;

-- 完成头长久保留；只有整份清单提交后，成功重放才可跳过部署及传输日志。
CREATE TABLE game_retirements (
    job_id INTEGER PRIMARY KEY CHECK(job_id>0),
    done INTEGER NOT NULL DEFAULT 0 CHECK(done IN (0,1)),
    stage_name TEXT,
    stage_id BLOB CHECK(length(stage_id)=16),
    CHECK((done=1)=(stage_name IS NULL)),
    CHECK((stage_name IS NULL)=(stage_id IS NULL))
) STRICT;

-- 槽号 -1 指任务目录，非负数只指 transfers 下已核准的计划成员；不接受任意路径。
CREATE TABLE game_retirement_files (
    job_id INTEGER NOT NULL REFERENCES game_retirements(job_id),
    member INTEGER NOT NULL CHECK(member>=-1),
    parent BLOB NOT NULL CHECK(length(parent)=16),
    name TEXT NOT NULL CHECK(name<>'' AND instr(name,'/')=0),
    stamp TEXT NOT NULL,
    PRIMARY KEY(job_id,member,name)
) STRICT;

-- 个人启动设置可在安装前编辑，换代或卸载也不删除；不依赖某一次发布登记。
CREATE TABLE game_launch_profiles (
    game_id TEXT PRIMARY KEY NOT NULL CHECK (game_id <> ''),
    profile TEXT NOT NULL CHECK (json_valid(profile) AND json_type(profile)='object' AND length(CAST(profile AS BLOB)) <= 10485760)
) STRICT;

-- 全局开关和每个导入器的配置独立写入，更新资源或卸载游戏不删除个人设置。
CREATE TABLE migoto_global (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1))
) STRICT;
INSERT INTO migoto_global(id, enabled) VALUES (1, 0);

CREATE TABLE migoto_importer_options (
    importer_id TEXT PRIMARY KEY NOT NULL CHECK (importer_id <> ''),
    options TEXT NOT NULL CHECK (json_valid(options) AND json_type(options) = 'object'
        AND length(CAST(options AS BLOB)) <= 65536)
) STRICT;

-- 历史在删除缓存或卸载组件后仍可查看；没有缓存外键、临时下载地址或分块信息。
CREATE TABLE install_history (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    kind TEXT NOT NULL CHECK (kind IN ('proton','dxvk','vkd3d','game','migoto','remote_mod','launcher_installer')),
    release_id TEXT NOT NULL CHECK (release_id <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('complete','cancelled','failed')),
    display_name TEXT NOT NULL,
    total_bytes INTEGER CHECK (total_bytes >= 0),
    error TEXT
) STRICT;

CREATE INDEX game_history_by_subject ON install_history(release_id,job_id DESC) WHERE kind='game';

CREATE INDEX completed_download_by_subject ON install_history(kind,release_id,job_id DESC) WHERE phase='complete';

-- 回执用于结算重放和安装归属，永久保留；下载中心只按这张可清空的索引翻页。
CREATE TABLE visible_install_history (
    job_id INTEGER PRIMARY KEY REFERENCES install_history(job_id) ON DELETE CASCADE
) STRICT;

-- 活动重试来源保留在父任务日志中；子任务结算时再与永久回执一并提交关联。
CREATE TABLE component_job_retries (
    failed_job INTEGER PRIMARY KEY REFERENCES install_history(job_id),
    retry_job INTEGER NOT NULL UNIQUE REFERENCES install_history(job_id),
    CHECK (failed_job > 0 AND retry_job > failed_job)
) STRICT;

-- 仅首次插入回执触发。游戏的幂等重放不会把已清除的记录重新加入列表。
CREATE TRIGGER show_new_install_history AFTER INSERT ON install_history BEGIN
    INSERT INTO visible_install_history(job_id) VALUES (NEW.job_id);
END;

CREATE TRIGGER retire_sophon_checkpoints AFTER INSERT ON install_history WHEN NEW.kind='game'
BEGIN DELETE FROM sophon_candidates WHERE job_id=NEW.job_id; END;

-- 成功发布可能由独立进程完成；终态和安装回执必须在同一事务可见。
CREATE TRIGGER settle_task_stage AFTER INSERT ON install_history BEGIN
    INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total,error)
    SELECT NEW.job_id,NEW.phase,'',now,now,
      CASE WHEN NEW.phase='complete' THEN NEW.total_bytes
           ELSE (SELECT received FROM task_stages WHERE job_id=NEW.job_id AND received IS NOT NULL ORDER BY sequence DESC LIMIT 1) END,
      NEW.total_bytes,NEW.error FROM (SELECT CAST(unixepoch('subsec')*1000 AS INTEGER) AS now);
END;

-- 持久化的是身份与提交意图，不含下载地址、Nexus 密钥或一次性授权。
CREATE TABLE remote_mod_jobs (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    game TEXT NOT NULL CHECK (game <> ''),
    install_task INTEGER NOT NULL CHECK (install_task > 0),
    provider TEXT NOT NULL CHECK (provider IN ('gamebanana','nexus')),
    item INTEGER NOT NULL CHECK (item > 0),
    file INTEGER NOT NULL CHECK (file > 0),
    name TEXT NOT NULL CHECK (name <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('queued','downloading','cancelling','publishing')),
    UNIQUE (game,install_task,provider,item,file)
) STRICT;

-- 恢复已核验的安装归属时不重放下载历史，避免触发可见性和结算记录。
CREATE TABLE game_installation_proofs (
    job_id INTEGER PRIMARY KEY REFERENCES game_installations(job_id) ON DELETE CASCADE
) STRICT;
