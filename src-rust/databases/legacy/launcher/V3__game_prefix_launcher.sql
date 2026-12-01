-- 启动器只信任已登记交付单；离线时仍保留属于实际安装渠道的启动要求。
ALTER TABLE game_installations ADD COLUMN prefix_launcher TEXT CHECK (prefix_launcher IS NULL OR json_valid(prefix_launcher));
