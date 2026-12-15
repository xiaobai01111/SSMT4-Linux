import assert from 'node:assert/strict'
import test from 'node:test'
import { parseWebsiteCatalog, websiteCatalog } from '../../../src/features/websites/catalog.ts'

test('推荐网址按资源分组且共用网站导航校验', () => {
  const groups = websiteCatalog()
  assert.equal(groups[0]?.title, 'websites.catalog.projects')
  assert.ok(groups.flatMap(group => group.sites).some(site => site.url === 'https://www.protondb.com/'))
  // 与个人书签一致，对外链使用规范后的真实地址。
  const entry = { name: 'Fixture', detail: 'Description', icon: 'link' as const, url: 'https://example.invalid' }
  const sample = { title: 'Category', sites: [entry] }
  assert.equal(parseWebsiteCatalog({ groups: [sample] })[0]?.sites[0]?.url, 'https://example.invalid/')
  // 资源发布和运行时不能以特殊协议、认证或控制符绕开导航校验。
  for (const url of ['javascript:alert(1)', 'file:///tmp/test', 'https://user@host.invalid', 'https://test.invalid/\tindirect']) {
    const sites = [{ ...entry, url }]
    assert.throws(() => parseWebsiteCatalog({ groups: [{ ...sample, sites }] }), /网址|网站目录/)
  }
})
