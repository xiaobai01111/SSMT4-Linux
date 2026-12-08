-- 只保留最近一次原位恢复提交；没有记录表示尚无此类提交。
CREATE TABLE metadata_recovery_commit (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    token TEXT NOT NULL CHECK (length(token)=32 AND instr(token,char(0))=0 AND token NOT GLOB '*[^0-9a-f]*')
) STRICT;
