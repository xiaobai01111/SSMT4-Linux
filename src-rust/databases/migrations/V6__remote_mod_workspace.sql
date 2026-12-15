-- 下载排队时冻结工作区。同一个附件可以分别安装到两个渲染模式。
CREATE TABLE remote_mod_queue (
    job_id INTEGER PRIMARY KEY CHECK (job_id > 0),
    game TEXT NOT NULL CHECK (game <> ''),
    install_task INTEGER NOT NULL CHECK (install_task > 0),
    workspace TEXT NOT NULL CHECK (workspace IN ('dx11','dx12')),
    provider TEXT NOT NULL CHECK (provider IN ('gamebanana','nexus')),
    item INTEGER NOT NULL CHECK (item > 0),
    file INTEGER NOT NULL CHECK (file > 0),
    name TEXT NOT NULL CHECK (name <> ''),
    phase TEXT NOT NULL CHECK (phase IN ('queued','downloading','cancelling','publishing')),
    UNIQUE (game,install_task,workspace,provider,item,file)
) STRICT;
-- 未记录工作区的任务只能结算，不能猜测存放位置或据此认领已发布的包。
-- 保留原任务编号、附件标识和字节采样，沿用历史表的可见性与终态触发器。
INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes,error)
SELECT job_id, 'remote_mod', game||':'||install_task||':'||provider||':'||item||':'||file,
       CASE WHEN phase='cancelling' THEN 'cancelled' ELSE 'failed' END, name,
       (SELECT total FROM task_stages WHERE job_id=jobs.job_id AND total IS NOT NULL ORDER BY sequence DESC LIMIT 1),
       CASE WHEN phase<>'cancelling' THEN '上次 Mod 下载未完成，请重新提交。' END
FROM remote_mod_jobs AS jobs;
DROP TABLE remote_mod_jobs;
ALTER TABLE remote_mod_queue RENAME TO remote_mod_jobs;
