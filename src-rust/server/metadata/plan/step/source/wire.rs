//! 不同授权以不同的外层版本名存放；旧宿主不能把它们当作普通前态。
use super::*;

// 库内授权可以附带已核对的上一代和回执；其文件与提交凭据由加载阶段复核。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DatabaseSource<T> {
    database_v1: T,
}

// 上一代授权要求核验坏掉的当前头，不是普通的目标摘要。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviousSource<T> {
    previous_v1: T,
}

// 原业务事务的成员只能随整组确认，旧读取端必须拒绝较新的封装。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReceiptSource<T> {
    receipt_v1: T,
}

// 整文件恢复不能让旧宿主误当成公开字段合并。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FullBackupSource<T> {
    full_backup_v1: T,
}

// 可移植投影必须绑定本机索引与初始配置，不能复用普通数据库封装。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortableSource<T> {
    portable_v1: T,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredSource<T> {
    Portable(PortableSource<T>),
    FullBackup(FullBackupSource<T>),
    Database(DatabaseSource<T>),
    Previous(PreviousSource<T>),
    Receipt(ReceiptSource<T>),
    Legacy(T),
}

impl Source {
    pub fn to_json(&self) -> io::Result<String> {
        // 顺序与旧版写入一致：数据库可以同时持有业务回执或上一代见证。
        let stored = match (
            self.portable.is_some(),
            self.full_backup.is_some(),
            self.database.is_some(),
            self.previous.is_some(),
            self.receipt_group.is_some(),
        ) {
            (true, ..) => StoredSource::Portable(PortableSource { portable_v1: self }),
            (_, true, ..) => StoredSource::FullBackup(FullBackupSource { full_backup_v1: self }),
            (_, _, true, ..) => StoredSource::Database(DatabaseSource { database_v1: self }),
            (_, _, _, true, _) => StoredSource::Previous(PreviousSource { previous_v1: self }),
            (_, _, _, _, true) => StoredSource::Receipt(ReceiptSource { receipt_v1: self }),
            _ => StoredSource::Legacy(self),
        };
        Ok(serde_json::to_string(&stored)?)
    }

    pub fn from_json(encoded: &str) -> io::Result<Self> {
        // 先按固定封装解析，再根据封装检查字段，避免缺少凭据时降级。
        let stored = serde_json::from_str::<StoredSource<Self>>(encoded)?;
        let (source, valid) = match stored {
            StoredSource::Portable(PortableSource { portable_v1 }) => signed(portable_v1, Self::portable_payload),
            StoredSource::FullBackup(FullBackupSource { full_backup_v1 }) => signed(full_backup_v1, Self::full_backup_payload),
            StoredSource::Database(DatabaseSource { database_v1 }) => signed(database_v1, Self::database_payload),
            StoredSource::Previous(PreviousSource { previous_v1 }) => signed(previous_v1, Self::previous_payload),
            StoredSource::Receipt(ReceiptSource { receipt_v1 }) => signed(receipt_v1, Self::receipt_payload),
            StoredSource::Legacy(source) => signed(source, Self::legacy_payload),
        };
        valid.then_some(source).ok_or_else(stale)
    }

    // 整文件和可移植设置都必须独占此步骤的业务授权，不接受混合凭据。
    fn standalone_config(&self) -> bool {
        self.database.is_none() && self.previous.is_none() && self.receipt_group.is_none() && self.receipt_database.is_none() && !self.keep
    }

    fn portable_payload(&self) -> bool {
        self.portable.is_some() && self.full_backup.is_none() && self.standalone_config() && self.config_bound()
    }

    fn full_backup_payload(&self) -> bool {
        self.full_backup.is_some()
            && self.portable.is_none()
            && self.standalone_config()
            && self.witness.as_deref().is_some_and(configuration::corrupted_witness)
    }

    fn database_payload(&self) -> bool {
        self.database.is_some() && !self.explicit_config()
    }

    // 旧回执仍允许 keep；没有回执的上一代和旧前态不能使用它。
    fn previous_payload(&self) -> bool {
        self.database.is_none() && self.previous.is_some() && self.receipt_group.is_none() && !self.keep && !self.explicit_config()
    }

    fn receipt_payload(&self) -> bool {
        self.database.is_none() && self.previous.is_none() && self.receipt_group.is_some() && !self.explicit_config()
    }

    fn legacy_payload(&self) -> bool {
        self.database.is_none() && self.previous.is_none() && self.receipt_group.is_none() && !self.keep && !self.explicit_config()
    }
}

// 在移动前核对同一个反序列化值，不重新解释 JSON 或分配新副本。
fn signed(source: Source, valid: impl FnOnce(&Source) -> bool) -> (Source, bool) {
    let valid = valid(&source);
    (source, valid)
}
