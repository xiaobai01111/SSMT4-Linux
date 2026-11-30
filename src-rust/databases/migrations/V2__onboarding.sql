-- 引导状态跟随活动业务库；新建和从 V1 升级都没有已完成的记录。
CREATE TABLE ui_onboarding (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    status TEXT NOT NULL CHECK (status IN ('started', 'completed'))
) STRICT;

INSERT INTO ui_onboarding (singleton, status) VALUES (1, 'started');
