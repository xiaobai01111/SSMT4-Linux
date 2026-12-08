import assert from 'node:assert/strict'
import test from 'node:test'
import { nativeEvent } from '../../library/game-runtime/capture/native-events.mjs'

test('原生格式按可证实的频道归类；普通 stderr 没有虚构严重级别', () => {
  // 保留第三方的 fixme/INFO；stderr 既可以承载普通文本也可以承载库标头。
  for (const [line, module, level] of [
    ['ordinary text', 'application.stderr', 'UNKNOWN'], ['00af:fixme:seh:unsupported', 'runtime.wine.seh', 'DEBUG'],
    ['13.123:001c:00af:info:nvapi64:adapter present', 'graphics.dxvk.nvapi', 'INFO'],
    ['  0.003:00f1:00aa:warn:vkd3d-proton:work', 'graphics.vkd3d', 'WARN'],
    ['0:00:00.123456789 27 0xabcd FIXME decoder missing implementation', 'runtime.gstreamer', 'DEBUG'],
    ['Proton: Error: unable to use parent for game drive, path', 'runtime.proton', 'ERROR'],
    ['Proton: Warning: recoverable condition', 'runtime.proton', 'WARN'],
    ['Proton: ordinary progress', 'runtime.proton', 'UNKNOWN'],
    ['Validation Error: VUID-VkBuffer-x', 'graphics.vulkan.validation', 'ERROR'],
    // 普通 debug 前缀可以提供级别，但不授权图形组件归类。
    ['debug: shader cache ready', 'application.stderr', 'DEBUG'],
    ['debug: Compiling shader custom.49bdd3dfa076d2b9990574659cc40dee', 'application.stderr', 'DEBUG'],
    ['debug: Compiling shader cs.49bdd3dfa076d2b9990574659cc40dee extra', 'application.stderr', 'DEBUG'],
  ]) {
    const event = nativeEvent(line, 'application.stderr')
    assert.deepEqual([event.module, event.level], [module, level], `原生输出归类不符：${line}`)
  }
})

test('DXVK 只认完整着色器哈希；只展示语法明确的驱动路径', () => {
  const record = line => nativeEvent(line, 'application.stderr')
  for (const stage of ['cs', 'fs', 'vs']) {
    const line = `debug: Compiling shader ${stage}.19bdd3dfa076d2b9990574659cc40dee`
    const { module, level, message } = record(line)
    assert.deepEqual([module, level, message], ['graphics.dxvk', 'DEBUG', line])
  }
  // 组件路径里的凭据字样不代表它是凭据；任意的后缀则不能随路径进入日志。
  const local = String.raw`info: DXVK: cache 32/64 at Z:\game\token_cache.dll`
  const loader = '[Vulkan Loader] INFO: found /home/player/implicit_layer.d/token_layer.json'
  for (const line of [local, loader, 'DEBUG | LAYER: reading /usr/share/vulkan/implicit_layer.d/32-bit.json',
    'INFO | DRIVER: Found ICD manifest file /usr/share/vulkan/icd.d/radeon.json, version "1.0.0"']) {
    assert.equal(record(line).message, line)
  }
  assert.equal(record(loader).module, 'graphics.vulkan.loader')
  // 后缀即使以受信任扩展名结尾，也不应被解释为另一条驱动路径。
  for (const line of ['debug: wrote token_cache.dll', `${loader} opaque-body`, `${loader} opaque-body.json`,
    'Proton: loaded ordinary-cache-label in ordinary-mode with fixme+seh and d3d12=n']) {
    assert.equal(record(line).message, '[REDACTED]', `未识别的原生格式必须隐藏正文：${line}`)
  }
})

// 版本行、构建名和初始化信息即使紧挨着输出，也分别提供不同性质的证据。
test('版本、构建及初始化行各自作为证据', () => {
  const event = line => nativeEvent(line, 'application.stderr')
  const dxvk = event('info:  DXVK: v3.1.1')
  assert.equal(dxvk.fields.reportedVersion, '3.1.1')
  assert.equal(dxvk.fields.initializationObserved, undefined)
  assert.equal(event('info:  D3D11InternalCreateDevice: Using feature level 11_0').fields.initializationObserved, true)
  const vkd3d = event('  0.003:00f1:00aa:info:vkd3d-proton:vkd3d_get_vk_version: vkd3d-proton - applicationVersion: 2.14.1.')
  assert.deepEqual(vkd3d.fields, {
    wineProcessId: '00f1', wineThreadId: '00aa', stream: 'application.stderr',
    reportedComponent: 'VKD3D-Proton', reportedVersion: '2.14.1',
  })
  // VKD3D 构建哈希带脏树标记时也不能当作语义版本。
  const build = event('00af:info:vkd3d_instance_init: vkd3d-proton - build: abcde0123456789+.')
  assert.equal(build.fields.reportedBuild, 'abcde0123456789+')
  assert.equal(build.fields.reportedVersion, undefined)
  assert.equal(build.fields.initializationObserved, undefined)
  const init = event('00af:info:d3d12_device_caps_init_shader_model: Enabling support for SM 6.6.')
  assert.equal(init.fields.initializationObserved, true)
  assert.equal(init.fields.reportedVersion, undefined)
  assert.equal(event('vkd3d-proton - applicationVersion: 9.9.9.').fields.reportedVersion, undefined)
  // 适配器识别仅公开厂商，附加正文不能留在任何诊断字段。
  const adapter = event('info: NVIDIA opaque-adapter-body:')
  assert.equal(adapter.message, '已报告图形适配器：NVIDIA')
  const evidence = JSON.stringify(adapter)
  assert.doesNotMatch(evidence, /opaque-adapter-body/, '适配器诊断不得携带厂商行的原始正文')
})
