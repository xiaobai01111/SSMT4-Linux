import assert from 'node:assert/strict'
import test from 'node:test'
import english from '../../../locales/en.json' with { type: 'json' }
import chinese from '../../../locales/zh-CN.json' with { type: 'json' }
import environmentEn from '../../../locales/onboarding/environment.en.json' with { type: 'json' }
import environmentZh from '../../../locales/onboarding/environment.zh-CN.json' with { type: 'json' }
import runtimeEn from '../../../locales/onboarding/runtime.en.json' with { type: 'json' }
import runtimeZh from '../../../locales/onboarding/runtime.zh-CN.json' with { type: 'json' }
import { translate } from '../../../src/shared/translate.ts'
import { validateRoutes } from '../../../src/router/validate.ts'
import { uiText } from '../../../src/shared/uiText.ts'

const placeholders = (text: string) => [...new Set(Array.from(text.matchAll(/\{([a-zA-Z]\w*)\}/g), match => match[1]))].sort()

// 翻译可调整语序；只比较占位符名称，不要求其出现顺序一致。
type Messages = Record<string, string>
const bundles: [Messages, Messages][] = [[english, chinese], [environmentEn, environmentZh], [runtimeEn, runtimeZh]]

// 每个页面包独立配对，不能依赖主字典的中文回退掩盖缺译。
test('语言包的语义键与动态参数成对登记', () => {
  for (const [en, zh] of bundles) {
    assert.deepEqual(Object.keys(en).sort(), Object.keys(zh).sort())
    for (const [key, text] of Object.entries(zh)) {
      assert.match(key, /^[a-z][a-zA-Z0-9]*(?:\.[a-z][a-zA-Z0-9]*)+$/)
      const translation = en[key]
      assert.ok(typeof text === 'string' && text.trim() && typeof translation === 'string' && translation.trim(), key)
      assert.deepEqual(placeholders(translation), placeholders(text), key)
    }
  }
})

test('切换语言只翻译已登记的提示，编号和系统原文不变', () => {
  // 已经存入状态的提示可在切换语言后重译，仍能按原编号检索日志。
  const reference = ' [诊断 f2a053db-0c7b-4154-ae30-3d9d8a6f0832]'
  assert.equal(translate('ja', 'app.navigation.home'), '主页')
  assert.equal(uiText('en', 'settings.preferences.readFailed' + reference), 'Couldn’t load your saved preferences.' + reference)
  assert.equal(uiText('en', 'EACCES: /home/user/{data}' + reference), 'EACCES: /home/user/{data}' + reference)
  assert.equal(translate('en', 'EACCES: {path}', { path: '/home/user' }), 'EACCES: {path}')
  assert.equal(translate('en', 'constructor'), 'constructor')
})

test('插值保留参数中的路径和花括号', () => {
  // 参数内容不是新的模板，路径中的 {id} 不能被再次替换。
  assert.equal(
    translate('en', 'cache.cleanup.itemIssue', { id: 42, reason: '/tmp/{id}/item' }),
    'Item 42 — /tmp/{id}/item',
  )
})

test('路由不能登记会将未知键展示给用户的导航文案', () => {
  // 自定义路由沿用严格校验，不让拼错的标签出现在主导航。
  const views = new Set(['HomeView.vue'])
  const route = { name: 'home', path: '/', component: 'HomeView.vue' }
  validateRoutes([{ ...route, navKey: 'app.navigation.home' }], views)
  assert.throws(() => validateRoutes([{ ...route, navKey: 'home.notRegistered' }], views), /navKey/)
})
