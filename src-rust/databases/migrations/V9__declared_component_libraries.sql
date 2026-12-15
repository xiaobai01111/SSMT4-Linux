-- 库类别使用资源声明的稳定标识。升级保留原安装、历史可见状态、失败重试关系和结算记录。
CREATE TABLE managed_installations_next (
    kind TEXT NOT NULL CHECK (
        length(kind) BETWEEN 1 AND 48 AND instr(kind, char(0)) = 0
        AND substr(kind, 1, 1) GLOB '[a-z0-9]' AND kind NOT GLOB '*[^a-z0-9_-]*'
        AND kind NOT IN ('constructor','__proto__','prototype')
    ),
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
INSERT INTO managed_installations_next SELECT * FROM managed_installations;
DROP TABLE managed_installations;
ALTER TABLE managed_installations_next RENAME TO managed_installations;
CREATE INDEX managed_installations_source ON managed_installations(kind, family_id) WHERE family_id IS NOT NULL;

-- 先复制父表和关联记录，再替换；复制时没有历史写入触发器，不会重做已完成的结算。
CREATE TABLE install_history_next (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    kind TEXT NOT NULL CHECK (
        length(kind) BETWEEN 1 AND 48 AND instr(kind, char(0)) = 0
        AND substr(kind, 1, 1) GLOB '[a-z0-9]' AND kind NOT GLOB '*[^a-z0-9_-]*'
        AND kind NOT IN ('constructor','__proto__','prototype')
    ),
    release_id TEXT NOT NULL CHECK (release_id <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('complete','cancelled','failed')),
    display_name TEXT NOT NULL,
    total_bytes INTEGER CHECK (total_bytes >= 0),
    error TEXT
) STRICT;
INSERT INTO install_history_next SELECT * FROM install_history;

-- 回执用于结算重放和安装归属，永久保留；下载中心只按这张可清空的索引翻页。
CREATE TABLE visible_install_history_next (
    job_id INTEGER PRIMARY KEY REFERENCES install_history_next(job_id) ON DELETE CASCADE
) STRICT;

-- 活动重试来源保留在父任务日志中；子任务结算时再与永久回执一并提交关联。
CREATE TABLE component_job_retries_next (
    failed_job INTEGER PRIMARY KEY REFERENCES install_history_next(job_id),
    retry_job INTEGER NOT NULL UNIQUE REFERENCES install_history_next(job_id),
    CHECK (failed_job > 0 AND retry_job > failed_job)
) STRICT;
INSERT INTO visible_install_history_next SELECT * FROM visible_install_history;
INSERT INTO component_job_retries_next SELECT * FROM component_job_retries;
DROP TABLE visible_install_history;
DROP TABLE component_job_retries;
DROP TABLE install_history;
ALTER TABLE install_history_next RENAME TO install_history;
ALTER TABLE visible_install_history_next RENAME TO visible_install_history;
ALTER TABLE component_job_retries_next RENAME TO component_job_retries;

CREATE INDEX game_history_by_subject ON install_history(release_id,job_id DESC) WHERE kind='game';

CREATE INDEX completed_download_by_subject ON install_history(kind,release_id,job_id DESC) WHERE phase='complete';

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
