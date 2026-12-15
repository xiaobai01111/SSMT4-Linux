-- 来源标识和工作区都由资源声明。持久化保留退役标识，执行时另查当前声明。
-- 与 valid_id 保持一致。SQLite 的 length 和 GLOB 在 NUL 处停止，必须单独排除。
CREATE TABLE remote_mod_queue (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    game TEXT NOT NULL CHECK (game <> ''),
    install_task INTEGER NOT NULL CHECK (install_task > 0),
    workspace TEXT NOT NULL CHECK (
        length(workspace) BETWEEN 1 AND 96 AND instr(workspace, char(0)) = 0
        AND workspace NOT GLOB '*[^a-z0-9_-]*'
        AND workspace NOT IN ('constructor','__proto__','prototype')
    ),
    provider TEXT NOT NULL CHECK (
        length(provider) BETWEEN 1 AND 96 AND instr(provider, char(0)) = 0
        AND provider NOT GLOB '*[^a-z0-9_-]*'
        AND provider NOT IN ('constructor','__proto__','prototype')
    ),
    item INTEGER NOT NULL CHECK (item > 0),
    file INTEGER NOT NULL CHECK (file > 0),
    name TEXT NOT NULL CHECK (name <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('queued','downloading','cancelling','publishing')),
    UNIQUE (game,install_task,workspace,provider,item,file)
) STRICT;

-- 保留每个编号、工作区、来源和阶段。历史与安装收据继续使用原复合键。
INSERT INTO remote_mod_queue(job_id,game,install_task,workspace,provider,item,file,name,phase)
SELECT job_id,game,install_task,workspace,provider,item,file,name,phase FROM remote_mod_jobs;
DROP TABLE remote_mod_jobs;
ALTER TABLE remote_mod_queue RENAME TO remote_mod_jobs;
