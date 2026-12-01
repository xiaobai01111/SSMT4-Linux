-- 外部目录只供定位和启动，不伪装成完成安装，也不授予本体维护权限。
CREATE TABLE game_directory_imports (
    game_id TEXT PRIMARY KEY NOT NULL CHECK (game_id <> ''),
    job_id INTEGER NOT NULL UNIQUE CHECK (job_id > 0),
    folder TEXT NOT NULL CHECK (folder <> '' AND instr(folder,'/')=0),
    root TEXT NOT NULL UNIQUE CHECK (substr(root,1,1)='/'),
    root_id BLOB NOT NULL UNIQUE CHECK (length(root_id)=32),
    channel TEXT NOT NULL,
    entry TEXT NOT NULL,
    -- 无工作区令牌表示只关联原任务的 C: 启动器；其发布收据仍独立验证。
    workspace_token TEXT CHECK (length(workspace_token)=32 AND workspace_token NOT GLOB '*[^0-9a-f]*'),
    prefix_launcher TEXT CHECK (prefix_launcher IS NULL OR json_type(prefix_launcher)='object'),
    -- 受管 C: 内部的外部正文随当前任务定位，不能回指搬迁前的备份。
    drive_relative TEXT CHECK (drive_relative IS NULL OR (workspace_token IS NULL
        AND drive_relative <> '' AND substr(drive_relative,1,1)<>'/')),
    CHECK (workspace_token IS NULL OR entry <> ''),
    CHECK (workspace_token IS NOT NULL OR prefix_launcher IS NULL)
) STRICT;
