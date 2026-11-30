//! 从活动总索引读取可选仓库；检测回执绑定实际配置和提交。

use super::{
    Store, invalid,
    manifest::{INDEX, Index},
};
use crate::server::{filesystem::UserDirs, source_catalog};
use serde::{Deserialize, Serialize};

use std::{collections::HashSet, io, path::PathBuf};

#[derive(Debug, Deserialize, Serialize)]
pub(in crate::server) struct Origin {
    // id 用于选择，name 随界面语言或发布者命名变化也不影响选择。
    pub id: String,
    pub name: String,
    pub commit_url: String,
    // 这个 JSON Pointer 应指向完整提交号，提交说明和分支名都不参与判定。
    pub commit_pointer: String,
    pub file_url: String,
    // 显式 files 的历史来源无需提供树接口。
    pub tree_url: Option<String>,
}

impl Origin {
    pub(super) fn full_restore(&self) -> bool {
        self.tree_url.as_deref().is_some_and(|url| url.contains("{commit}"))
    }

    fn validate(&self) -> io::Result<()> {
        if self.id.is_empty() || self.id.len() > 128 || self.name.trim().is_empty() {
            return Err(invalid("资源来源必须有名称和有效的 id"));
        }
        source_catalog::https(&self.commit_url)?;
        self.validate_file_template()?;
        // 验证替换后的 URL；实际路径还须通过资源白名单。
        let expanded = self.file_url.replace("{commit}", "0").replace("{path}", INDEX);
        source_catalog::https(&expanded)?;
        Ok(())
    }

    fn validate_file_template(&self) -> io::Result<()> {
        if !self.commit_pointer.starts_with('/') || !self.file_url.contains("{commit}") || !self.file_url.contains("{path}") {
            return Err(invalid("资源来源必须指定提交的 JSON Pointer 和含 {commit}、{path} 的文件地址"));
        }
        Ok(())
    }

    // 即使 id 相同，更换分支、仓库或响应字段也会使先前的确认失效。
    pub fn key(&self) -> io::Result<String> {
        let bytes = serde_json::to_vec(self)?;
        Ok(super::templates::digest(&bytes))
    }
}

pub(in crate::server) struct Origins {
    // 显示确切来源文件，编辑时可区分活动目录和继承的分发模板。
    pub path: PathBuf,
    pub entries: Vec<Origin>,
}

impl Origins {
    pub fn config_path() -> io::Result<PathBuf> {
        // 即使总索引有语法错误，编辑器仍能定位活动文件。
        Ok(UserDirs::current()?.data_dir().join("resource").join(INDEX))
    }

    pub fn load(store: &Store) -> io::Result<Self> {
        let bytes = store.contents(INDEX)?;
        let entries = match Self::snapshot(&bytes)? {
            Some(entries) => entries,
            // 旧索引省略来源时只继承下载配置。状态读取不改写远程交付的索引原文。
            None => Self::distribution()?.entries,
        };
        Ok(Self { path: Self::config_path()?, entries })
    }

    /// 缺失态只从分发总索引选择下载地址，不在活动目录伪造任何资源文件。
    pub fn distribution() -> io::Result<Self> {
        let bundle = std::env::current_dir()?.join(super::templates::BUNDLE);
        let path = bundle.join(INDEX);
        let entries = match super::templates::load(&bundle, INDEX)? {
            Some(bytes) => Self::snapshot(&bytes)?.unwrap_or_default(),
            // 独立二进制也能显示缺失状态，但不推测任何下载地址。
            None => Vec::new(),
        };
        Ok(Self { path, entries })
    }

    /// 恢复时预先验证将来桌面选择的来源，明确的空列表和历史索引的省略含义不同。
    pub fn snapshot(bytes: &[u8]) -> io::Result<Option<Vec<Origin>>> {
        #[derive(Deserialize)]
        struct Fields {
            sources: Option<Vec<Origin>>,
        }
        let fields: Fields = toml::from_slice(bytes).map_err(invalid)?;
        let Some(entries) = fields.sources else {
            return Ok(None);
        };
        let mut ids = HashSet::new();
        for origin in &entries {
            origin.validate()?;
            if !ids.insert(&origin.id) {
                return Err(invalid(format!("资源来源 id 重复：{}", origin.id)));
            }
        }
        Ok(Some(entries))
    }

    pub fn selected(&self, id: Option<&str>) -> io::Result<&Origin> {
        // 首次检测默认使用第一项。显式选择已删除时要求重新检测。
        self.entries
            .iter()
            .find(|item| id.is_none_or(|id| item.id == id))
            .ok_or_else(|| invalid(format!("请在 {} 配置资源来源或重新选择", self.path.display())))
    }

    // 界面只接收可展示的名称与身份，原始 URL 模板不会作为可调用的参数返回。
    pub fn choices(&self) -> io::Result<Vec<serde_json::Value>> {
        self.entries.iter().map(|s| Ok(serde_json::json!({"id":s.id,"name":s.name,"key":s.key()?}))).collect()
    }

    pub fn confirmed(&self, key: Option<&str>) -> io::Result<&Origin> {
        // 兼容旧命令行的单提交参数，桌面调用总会附带检测时的来源摘要。
        let Some(key) = key else {
            return self.selected(None);
        };
        for origin in &self.entries {
            if origin.key()? == key {
                return Ok(origin);
            }
        }
        Err(invalid("资源来源已变更，请重新检测。"))
    }
}

/// 旧来源省略 sources 时继承本地配置；首次迁移时已有显式配置优先于新默认值。
pub(super) fn with_sources(bytes: &[u8], previous: &[u8], next: Index) -> io::Result<Option<Vec<u8>>> {
    let Some(defaults) = inherited_sources(previous, &next)? else {
        return Ok(None);
    };
    // 覆写来源时使用已验证的新路径顺序，不能意外还原旧索引的文件列表。
    let mut fields = toml::Table::new();
    fields.insert("sources".into(), toml::Value::try_from(defaults).map_err(invalid)?);
    let header;
    let prefix = if next.sources.is_some() {
        if let Some(files) = next.files {
            fields.insert("files".into(), toml::Value::try_from(files).map_err(invalid)?);
        }
        // 保留有界版本头，即使重新编码的 files 列表会占据很长的一行。
        let version = toml::Value::try_from(next.version).map_err(invalid)?;
        header = format!("version = {version}\n\n");
        header.as_bytes()
    } else {
        // 新候选省略来源时只追加配置，保留已验证的上游原文。
        bytes
    };
    let fields = toml::to_string(&fields).map_err(invalid)?;
    let mut published = Vec::with_capacity(prefix.len() + 1 + fields.len());
    published.extend_from_slice(prefix);
    published.push(b'\n');
    published.extend_from_slice(fields.as_bytes());
    Ok(Some(published))
}

fn inherited_sources(previous: &[u8], next: &Index) -> io::Result<Option<Vec<toml::Table>>> {
    if let Some(local) = Index::from_bytes(previous)?.sources {
        // 空列表也是用户明确选择；相同配置不重写字节。
        return Ok((next.sources.as_ref() != Some(&local)).then_some(local));
    }
    if next.sources.is_some() {
        return Ok(None);
    }
    // 两侧都省略时沿用发行来源，发行树不存在时继续保留省略状态。
    super::templates::load(std::path::Path::new(super::templates::BUNDLE), INDEX)?
        .map(|bytes| Index::from_bytes(&bytes).map(|index| index.sources))
        .transpose()
        .map(Option::flatten)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_keeps_explicit_mirrors_and_publishes_the_new_file_order() -> io::Result<()> {
        let mirror = "\n[[sources]]\nid='custom'\nname='Custom'\n\
            commit_url='https://custom.test/commit'\ncommit_pointer='/sha'\n\
            file_url='https://custom.test/{commit}/{path}'\n";
        // 模拟远端在迁移时附带自己的默认来源，且路径顺序不按字典排列。
        let previous = format!("version = 3\n{mirror}");
        let candidate = format!(
            "version = '1.0.0'\nfiles = ['Vkd3d/sources.toml', 'Dxvk/sources.toml']\n{}",
            mirror.replace("custom", "distribution"),
        );
        let next = Index::from_bytes(candidate.as_bytes())?;
        let published = with_sources(candidate.as_bytes(), previous.as_bytes(), next)?.ok_or_else(|| invalid("迁移夹具未保留原有镜像"))?;
        let index = Index::from_bytes(&published)?;
        assert_eq!(index.version.to_string(), "1.0.0");
        assert_eq!(index.files.ok_or_else(|| invalid("迁移夹具丢失文件列表"))?, ["Vkd3d/sources.toml", "Dxvk/sources.toml"],);
        let sources = Origins::snapshot(&published)?.ok_or_else(|| invalid("迁移夹具丢失来源"))?;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].id, "custom");
        assert_eq!(sources[0].commit_url, "https://custom.test/commit");
        Ok(())
    }
}
