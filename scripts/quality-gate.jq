# 带路径输出每项不合格的数据；分数使用 JSON 原值，不读取排行榜的显示取整。
def score_ok: type == "number" and . >= 95 and . <= 100;
def required_metrics: [
  "cyclomatic_complexity", "cognitive_complexity", "nesting_depth",
  "function_length", "file_length", "parameter_count", "code_duplication",
  "structure_analysis", "error_handling", "comment_ratio", "naming_convention"
];
def failures:
  (if (.overallScore | score_ok) then empty else [".", "overallScore", .overallScore] end),
  (.files[] | .path as $path |
    (if (.score | score_ok) then empty else [$path, "score", .score] end),
    ((required_metrics - [(.metrics // [])[].name])[] | [$path, ., "缺失"]),
    ((.metrics // [])[] |
      select((.normalizedScore | score_ok | not) or (.name == "comment_ratio" and .severity != "info")) |
      [$path, .name, .normalizedScore, .severity]));

if length != 1 or (.[0].files | type != "array" or length == 0) then
  "缺少有效的项目质量报告\n" | halt_error(1)
elif .[0]."$schema".version != "2.2.2" then
  "请使用 fuck-u-code 2.2.2 生成项目质量报告\n" | halt_error(1)
else
  .[0] | [failures] |
  if length == 0 then true else (map(@tsv) | join("\n")) + "\n" | halt_error(1) end
end
