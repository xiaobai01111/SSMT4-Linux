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
    assert.deepEqual([event.module, event.level, event.message], [module, level, line], `原生输出归类不符：${line}`)
  }
})

test('DXVK 只从完整着色器哈希识别编译行；驱动附注原样显示', () => {
  const record = line => nativeEvent(line, 'application.stderr')
  for (const stage of ['cs', 'fs', 'vs']) {
    const line = `debug: Compiling shader ${stage}.19bdd3dfa076d2b9990574659cc40dee`
    const { module, level, message } = record(line)
    assert.deepEqual([module, level, message], ['graphics.dxvk', 'DEBUG', line])
  }
  // 驱动加载行可含附注，组件归类不能以截去附注为代价。
  const loader = '[Vulkan Loader] INFO: Found ICD manifest file /usr/share/vulkan/icd.d/radeon.json, version "1.0.0"; ignoring duplicate'
  assert.deepEqual([record(loader).module, record(loader).message], ['graphics.vulkan.loader', loader])
  const dll = String.raw`info: DXVK: loading Z:\game\token_cache.dll`
  assert.deepEqual([record(dll).module, record(dll).message], ['graphics.dxvk', dll])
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
  // 保留完整设备行；结构化适配器证据仍只表示已识别的厂商。
  const line = 'info: NVIDIA GeForce RTX 4070:'
  const adapter = event(line)
  assert.equal(adapter.message, line)
  assert.equal(adapter.fields.reportedAdapter, 'NVIDIA')
})

test('识别的故障保留原始描述与结构化代码', () => {
  // 图形设备丢失与 Wine 异常使用不同故障码，正文仍保留定位信息。
  for (const [message, module, event, code] of [
    ['err: DxvkDevice: submission failed: VK_ERROR_DEVICE_LOST', 'graphics.gpu.device', 'device_lost_reported', 'VK_ERROR_DEVICE_LOST'],
    ['wine: Unhandled page fault on read access to 0000000000000028', 'application.crash', 'runtime_crash', 'WINE_UNHANDLED_EXCEPTION'],
  ]) {
    const record = nativeEvent(message, 'application.stderr')
    assert.deepEqual([record.message, record.module, record.event, record.code, record.fields.stream],
      [message, module, event, code, 'application.stderr'])
  }
})
