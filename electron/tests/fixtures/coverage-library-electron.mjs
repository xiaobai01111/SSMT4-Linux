import assert from 'node:assert/strict'

// 未在用例中设置的文件窗口和系统打开动作必须暴露意外调用，不触及实际桌面。
export const dialog = {
  showOpenDialog: () => assert.fail('文件选择器没有预期回执'),
}
export const shell = {
  openPath: () => assert.fail('系统路径没有预期回执'),
}
