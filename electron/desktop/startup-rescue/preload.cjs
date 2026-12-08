const { ipcRenderer } = require('electron')

window.addEventListener('DOMContentLoaded', () => {
  // 页面参数由救援主进程通过启动参数一次性交付，不从用户档案读取。
  const flag = '--ssmt4-rescue-view='
  const argument = process.argv.find(arg => arg.startsWith(flag)).slice(flag.length)
  const { language, labels, diagnostic } = JSON.parse(decodeURIComponent(argument))
  const find = id => document.getElementById(id)
  const modal = find('rescue-confirmation')
  const confirm = find('rescue-confirm')
  document.documentElement.lang = language
  document.title = labels['desktop.startupRescue.title']
  for (const node of document.querySelectorAll('[data-label]')) node.textContent = labels[`desktop.startupRescue.${node.dataset.label}`]
  find('rescue-diagnostic').textContent = JSON.stringify(diagnostic, null, 2)
  // 只有真实点击能进入重试确认，页面脚本不能代为提交回执。
  find('rescue-retry').addEventListener('click', event => { if (event.isTrusted) modal.showModal() })
  find('rescue-cancel').addEventListener('click', () => modal.close())
  confirm.addEventListener('click', async event => {
    if (!event.isTrusted || !modal.open) return
    confirm.disabled = true
    // 主进程确认后会退出；只有失败时才恢复按钮，不向页面转发 IPC 细节。
    if (await ipcRenderer.invoke('ssmt4:startup-rescue:retry').catch(() => false)) return
    confirm.disabled = false
    find('rescue-error').hidden = false
  })

  const portable = (key, fields = {}) => labels[`dataRecovery.portable.${key}`].replace(/\{(\w+)\}/g, (_, name) => fields[name])
  for (const node of document.querySelectorAll('[data-portable-label]')) node.textContent = portable(node.dataset.portableLabel)
  // 救援只核验包，不暴露导出或还原入口；调用失败统一按无回执处理。
  const invoke = (...args) => ipcRenderer.invoke('ssmt4:metadata:portable-settings', ...args).then(reply => reply?.value, () => null)
  const choose = find('rescue-portable-open')
  const status = find('rescue-portable-status')
  const view = find('rescue-portable-dialog')
  const form = find('rescue-portable-form')
  const input = find('rescue-portable-code')
  const verify = find('rescue-portable-verify')
  const error = find('rescue-portable-error')
  const preview = find('rescue-portable-preview')
  const close = find('rescue-portable-close')
  let candidate
  // 只保存主进程发放的短期标识，文件的路径和正文始终留在主进程。
  choose.addEventListener('click', async event => {
    if (!event.isTrusted || choose.disabled || view.open) return
    choose.disabled = true
    status.hidden = true
    const reply = await invoke('choose')
    choose.disabled = false
    // 取消选择不会打开对话框；焦点回到原入口以便重新选择。
    if (reply?.status !== 'selected') {
      status.textContent = portable(reply?.status === 'cancelled' ? 'cancelled' : 'chooseError')
      status.hidden = false
      choose.focus()
      return
    }
    candidate = reply.id
    view.showModal()
  })
  input.addEventListener('input', () => {
    verify.disabled = !/^[a-f0-9]{64}$/i.test(input.value.trim())
  })
  form.addEventListener('submit', async event => {
    event.preventDefault()
    if (!event.isTrusted || !view.open || verify.disabled || close.disabled || !candidate) return
    verify.disabled = close.disabled = input.disabled = true
    error.hidden = true
    // 发送规范化值后立即清空输入，失败也不把恢复码放回页面。
    const code = input.value.trim().toLowerCase()
    input.value = ''
    const reply = await invoke('verify', candidate, code)
    close.disabled = input.disabled = false
    if (reply?.status !== 'preview') {
      error.hidden = false
      input.focus()
      return
    }
    // 主进程在只读核验成功时已丢弃候选，关闭时无需再发送标识。
    candidate = undefined
    form.hidden = true
    // 只显示已验证的公开字段，不渲染包正文或原始错误。
    preview.textContent = [
      portable('verifiedSource', { id: reply.sourceId }),
      portable('list', { games: reply.homeGameIds.join(', ') }),
      portable('selected', { game: reply.homeGameSelected }),
    ].join('\n')
    preview.hidden = false
    close.focus()
  })
  function closePackage() {
    if (close.disabled) return
    try {
      view.close()
    } finally {
      // 关闭时同时清掉候选、恢复码和预览，不为下次打开保留上次结果。
      if (candidate) void invoke('discard', candidate)
      candidate = undefined
      input.value = ''
      verify.disabled = error.hidden = preview.hidden = true
      form.hidden = false
      preview.textContent = ''
      choose.focus()
    }
  }
  close.addEventListener('click', closePackage)
  view.addEventListener('cancel', event => { event.preventDefault(); closePackage() })
}, { once: true })
