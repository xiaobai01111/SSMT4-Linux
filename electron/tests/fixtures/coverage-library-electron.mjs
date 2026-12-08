import assert from 'node:assert/strict'

// 未在用例中设置的文件窗口和系统打开动作必须暴露意外调用，不触及实际桌面。
export const dialog = {
  showOpenDialog: () => assert.fail('文件选择器没有预期回执'),
}
export const shell = {
  openPath: () => assert.fail('系统路径没有预期回执'),
}
// 查询依赖或打开路径不应读取主屏；分辨率仅属于实际启动。
export const screen = {
  getPrimaryDisplay: () => assert.fail('此操作不应读取显示器'),
}
