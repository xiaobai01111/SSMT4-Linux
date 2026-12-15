//! 预览与宿主按同一份有序映射生成可编辑项。入口、依赖与模板归宿主独立控制。
use super::{Field, Kind, Protocol, Tool, Value, invalid, io, paths, tool};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

// 名称只引用启动时固定的资源，值独立属于每次游戏会话。
pub(crate) type Sections = Vec<(&'static str, Vec<(&'static str, String)>)>;

// 仅独立文档需要声明换行格式，补丁模式保留用户模板的既有格式。
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Newline {
    Lf,
    Crlf,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Row {
    section: String,
    key: String,
    field: Option<String>,
    #[serde(default)]
    values: BTreeMap<String, String>,
    inherit_language: Option<String>,
    fallback: Option<String>,
    #[serde(default)]
    windows_path: bool,
    copy: Option<String>,
}

// 这些值只能由宿主计算，资源不能直接选择要调用的函数或读取系统环境。
#[derive(Default)]
struct Context<'a> {
    language: Option<&'a str>,
    windows: Option<fn(&Path) -> String>,
}

pub(super) fn name(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// 只允许单个短字面量，不允许控制字符、表达式、脚本、路径和额外的配置行。
pub(super) fn token(value: &str) -> bool {
    (1..=128).contains(&value.len()) && value != ".." && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(super) fn scalar(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

impl Row {
    pub(super) fn copy_pair(&self) -> Option<(&str, &str)> {
        self.field.as_deref().zip(self.copy.as_deref())
    }

    fn valid_mapping(&self, field: &Field) -> bool {
        // 继承语言只可用作枚举索引，不能作为目录或文件来源。
        if self.inherit_language.is_some() && field.kind != Kind::Select {
            return false;
        }
        // 路径不能通过选项字典，也不允许把文件原件路径写入可写配置。
        match field.kind {
            Kind::File => self.copy.as_deref().is_some_and(paths::valid_copy) && !self.windows_path && self.values.is_empty(),
            Kind::Directory => self.windows_path && self.copy.is_none() && self.values.is_empty(),
            _ => !self.windows_path && self.copy.is_none() && !self.values.is_empty(),
        }
    }

    // 固定行可以省略输入字段。绑定行必须和相应的控件类型一致。
    fn valid(&self, fields: &[Field]) -> bool {
        if !name(&self.section) || !name(&self.key) || self.fallback.as_deref().is_some_and(|value| !token(value)) {
            return false;
        }
        let Some(key) = &self.field else {
            return self.fallback.is_some() && !self.windows_path && self.copy.is_none();
        };
        fields.iter().find(|field| field.key == *key).is_some_and(|field| self.valid_mapping(field))
    }

    fn selected(&self, settings: &Value, language: Option<&str>) -> Option<String> {
        let value = settings.get(self.field.as_deref()?).map(scalar);
        // 跟随界面语言的值也必须命中显式允许的映射，不能转发未知语言标记。
        if self.inherit_language.is_some() && (value.is_none() || value == self.inherit_language) {
            return language.map(str::to_owned);
        }
        value.filter(|text| !text.is_empty())
    }

    fn output(&self, settings: &Value, context: &Context<'_>) -> io::Result<Option<String>> {
        // 没有显式选项时仅写入资源指定的模板行，其余键沿用上游文件原值。
        let Some(value) = self.selected(settings, context.language) else { return Ok(self.fallback.clone()) };
        if self.windows_path {
            let convert = context.windows.ok_or_else(|| invalid("当前协议不允许传入本地目录。"))?;
            return Ok(Some(convert(Path::new(&value))));
        }
        let mapped = self.values.get(&value);
        Ok(self.copy.as_ref().or(mapped).cloned())
    }

    // 先合并同名节，输出的节和键按首次出现的位置排序，避免影响已有配置读取顺序。
    fn push(&'static self, sections: &mut Sections, value: String) {
        if let Some((_, fields)) = sections.iter_mut().find(|(section, _)| *section == self.section) {
            fields.push((&self.key, value));
        } else {
            sections.push((&self.section, vec![(&self.key, value)]));
        }
    }
}

impl Tool {
    pub(super) fn check_rows(&self) -> io::Result<()> {
        // 工具在 Windows 下查找节和键时不区分大小写，冲突项必须在发布前拒绝。
        let mut keys = HashSet::new();
        for row in &self.preview {
            let identity = (row.section.to_ascii_lowercase(), row.key.to_ascii_lowercase());
            if !keys.insert(identity) || !row.valid(&self.fields) {
                return Err(invalid("工具节、键或字段映射无效。"));
            }
            if !row.values.values().all(|value| token(value)) {
                return Err(invalid("工具选项只能映射为单个字面量。"));
            }
        }
        self.check_paths()
    }

    fn check_paths(&self) -> io::Result<()> {
        let copies = self.preview.iter().filter_map(Row::copy_pair).count();
        let managed = self.protocols.as_slice() == [Protocol::Addon];
        let files = self.fields.iter().filter(|field| field.kind == Kind::File).count();
        let paths = self.fields.iter().any(|field| matches!(field.kind, Kind::File | Kind::Directory));
        // 只有受管目录协议会在使用前检查磁盘权限和副本上限。
        if paths != managed || files != copies || copies != usize::from(managed) {
            return Err(invalid("当前工具协议的目录或独占副本声明无效。"));
        }
        Ok(())
    }

    fn sections(&'static self, settings: &Value, context: Context<'_>) -> io::Result<Sections> {
        // 档案为空时只包含明确的模板行。查询和运行两条入口都独立复核输入。
        if !settings.is_null() {
            self.validate(settings)?;
        }
        let mut sections = Sections::new();
        for row in &self.preview {
            let Some(value) = row.output(settings, &context)? else { continue };
            row.push(&mut sections, value);
        }
        Ok(sections)
    }
}

// 仅替换模板的可编辑区域。禁止覆盖入口、文件包含和运行库选择相关的节。
pub(crate) fn overrides(protocol: Protocol, settings: &Value) -> io::Result<Sections> {
    let sections = tool(protocol)?.sections(settings, Context::default())?;
    for (name, _) in &sections {
        if !matches!(name.to_ascii_lowercase().as_str(), "input" | "rendering" | "system" | "hunting") {
            return Err(invalid("模板不允许改写该配置节。"));
        }
    }
    Ok(sections)
}

// 独立配置选择声明的换行符。工具目录仅接受宿主提供的路径转换器。
pub(crate) fn content(protocol: Protocol, settings: &Value, input: (Option<&str>, fn(&Path) -> String)) -> io::Result<String> {
    let definition = tool(protocol)?;
    let newline = match definition.newline {
        Some(Newline::Lf) => "\n",
        Some(Newline::Crlf) => "\r\n",
        None => return Err(invalid("缺少工具配置的换行格式。")),
    };
    let mut content = String::new();
    let context = Context { language: input.0, windows: Some(input.1) };
    for (section, fields) in definition.sections(settings, context)? {
        content.push_str(&format!("[{section}]{newline}"));
        for (key, value) in fields {
            content.push_str(&format!("{key}={value}{newline}"));
        }
    }
    Ok(content)
}
