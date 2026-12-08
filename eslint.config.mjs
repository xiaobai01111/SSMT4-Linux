import stylistic from '@stylistic/eslint-plugin'
import typescript from '@typescript-eslint/parser'
import vue from 'eslint-plugin-vue'

export default [
  // 使用 Vue 官方基础配置检查 SFC 解析，不引入与现有布局冲突的模板风格规则。
  ...vue.configs['flat/base'],
  { files: ['**/*.{ts,mts}'], languageOptions: { parser: typescript } },
  {
    files: ['**/*.vue'],
    // Vue 模板交给 Vue 解析器；脚本及模板表达式允许 TypeScript 语法。
    languageOptions: { parserOptions: { parser: typescript } },
    rules: { 'vue/no-duplicate-attributes': 'error', 'vue/valid-v-for': 'error' },
  },
  {
    files: ['electron/**/*.mjs'],
    ignores: ['electron/tests/**', 'electron/desktop/diagnostics/**', 'electron/shared/{ipc,business-ipc}.mjs'],
    // 新业务入口也必须自动采集；日志管道自身不能再被这个拦截器观测。
    rules: { 'no-restricted-syntax': ['error', {
      selector: 'CallExpression[callee.property.name="handle"]:matches([callee.object.property.name="ipc"], [callee.object.name="ipcMain"])',
      message: '业务 IPC 必须通过 bindOperation 注册；在 prepare 校验参数，在 run 执行业务。',
    }] },
  },
  {
    files: ['**/*.{js,cjs,mjs,ts,mts,vue}'],
    plugins: { '@stylistic': stylistic },
    rules: {
      'no-constant-binary-expression': 'error',
      'no-debugger': 'error',
      'no-dupe-keys': 'error',
      'no-unreachable': 'error',
      'no-unsafe-finally': 'error',
      // 仅修复稳定的文件布局约定，不因启用门禁批量重排已有模板和脚本。
      '@stylistic/eol-last': 'error',
      '@stylistic/linebreak-style': ['error', 'unix'],
      '@stylistic/no-trailing-spaces': 'error',
    },
  },
]
