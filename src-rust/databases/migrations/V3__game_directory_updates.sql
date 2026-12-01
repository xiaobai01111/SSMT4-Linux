-- 导入身份与受管安装收据分开；一次检查只产生一代可确认的令牌。
CREATE TABLE game_directory_updates (
    token TEXT PRIMARY KEY NOT NULL CHECK (length(token)=32 AND token NOT GLOB '*[^0-9a-f]*'),
    game_id TEXT NOT NULL,
    job_id INTEGER NOT NULL CHECK (job_id>0),
    current INTEGER NOT NULL DEFAULT 1 CHECK (current IN (0,1)),
    phase TEXT NOT NULL CHECK (phase IN ('checking','ready','applying','interrupted','complete','failed')),
    quality TEXT NOT NULL,
    version TEXT NOT NULL DEFAULT '',
    -- 成功回执绑定目标清单原文；可回收的下载缓存另存展开计划摘要。
    target_sha256 TEXT CHECK (length(target_sha256)=64 AND target_sha256 NOT GLOB '*[^0-9a-f]*'),
    download_bytes INTEGER NOT NULL DEFAULT 0 CHECK (download_bytes>=0),
    added INTEGER NOT NULL DEFAULT 0 CHECK (added>=0),
    replaced INTEGER NOT NULL DEFAULT 0 CHECK (replaced>=0),
    error TEXT,
    -- 写入前先持久记录可能已开始发布；断电后不能把半更新目录交给另一份计划。
    publishing INTEGER NOT NULL DEFAULT 0 CHECK (publishing IN (0,1)),
    payload TEXT CHECK (payload IS NULL OR json_type(payload)='object'),
    CHECK (payload IS NOT NULL OR current=0 OR phase NOT IN ('ready','applying','interrupted'))
) STRICT;

CREATE UNIQUE INDEX game_directory_update_current ON game_directory_updates(game_id) WHERE current=1;

-- 只加载所查询的一页。完整差异证据仅由已受理的工人读取。
CREATE TABLE game_directory_update_changes (
    token TEXT NOT NULL REFERENCES game_directory_updates(token) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal>=0),
    change TEXT NOT NULL CHECK (json_type(change)='object'),
    PRIMARY KEY (token,ordinal)
) STRICT, WITHOUT ROWID;

-- 更正入口即使后来又改回，也不能重新激活旧计划；保留缓存归属供工人回收。
CREATE TRIGGER game_directory_update_rebound AFTER UPDATE OF entry ON game_directory_imports
WHEN OLD.entry<>NEW.entry BEGIN
    UPDATE game_directory_updates SET current=0 WHERE current=1 AND game_id=OLD.game_id;
END;

CREATE TRIGGER game_directory_update_unbound AFTER DELETE ON game_directory_imports BEGIN
    UPDATE game_directory_updates SET current=0 WHERE current=1 AND game_id=OLD.game_id;
END;
