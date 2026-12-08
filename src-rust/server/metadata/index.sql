-- 此格式仅供固定恢复库使用，与活动数据库的 refinery 版本无关。
PRAGMA application_id=1397576756;
PRAGMA user_version=1;
CREATE TABLE identity (id TEXT PRIMARY KEY NOT NULL);
-- dev 是建库时的卷内登记编号，不随系统重新枚举设备而改写；固定标记另行证明原卷。
CREATE TABLE objects (digest TEXT PRIMARY KEY NOT NULL, dev INTEGER NOT NULL, ino INTEGER NOT NULL);
CREATE TABLE links (parent TEXT NOT NULL REFERENCES objects(digest) ON DELETE CASCADE, child TEXT NOT NULL REFERENCES objects(digest), PRIMARY KEY(parent,child));
-- NULL 是可信的删除凭据；缺行表示从未为该键建立基线。
CREATE TABLE heads (kind TEXT NOT NULL, key TEXT NOT NULL, format INTEGER NOT NULL DEFAULT 1, current TEXT REFERENCES objects(digest), previous TEXT REFERENCES objects(digest), generation INTEGER NOT NULL, result TEXT NOT NULL DEFAULT 'consistent', PRIMARY KEY(kind,key));
CREATE TABLE receipts (id TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, before TEXT REFERENCES objects(digest), after TEXT REFERENCES objects(digest), PRIMARY KEY(kind,key));
CREATE INDEX receipts_by_commit ON receipts(id);
-- 报告只保留指纹和公开字段；计划钉住被选中的可信版本与实测版本。
CREATE TABLE state (name TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL);
CREATE TABLE steps (ordinal INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, action TEXT NOT NULL, source TEXT, target TEXT REFERENCES objects(digest), done INTEGER NOT NULL DEFAULT 0);
CREATE TABLE archive (seq INTEGER PRIMARY KEY, kind TEXT NOT NULL,key TEXT NOT NULL,digest TEXT REFERENCES objects(digest),UNIQUE(kind,key,digest));
-- Chromium 没有原卷上的可移走文件；只保全覆盖前严格校验过的逻辑记录。
CREATE TABLE originals (kind TEXT NOT NULL,key TEXT NOT NULL,digest TEXT NOT NULL REFERENCES objects(digest),PRIMARY KEY(kind,key,digest));
CREATE TABLE browser_observations(origin TEXT NOT NULL,role TEXT NOT NULL,digest TEXT NOT NULL REFERENCES objects(digest),PRIMARY KEY(origin,role));
-- 回收只看真实的对象引用，绝不能在写者改变头指针时回收渲染器仍在比较的值。
CREATE VIEW pinned(digest) AS SELECT current FROM heads UNION ALL SELECT previous FROM heads
  UNION ALL SELECT before FROM receipts UNION ALL SELECT after FROM receipts UNION ALL SELECT target FROM steps
  UNION ALL SELECT digest FROM originals UNION ALL SELECT digest FROM archive
  UNION ALL SELECT digest FROM browser_observations UNION ALL SELECT child FROM links;
