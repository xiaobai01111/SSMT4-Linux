import type { PortableSettingsReply } from '../../desktop/metadata'
import type { Language } from '../../desktop/preferences'

// 救援页的只读预览只依赖已核验的公开字段，不接收提交能力。
type SelectedPackage = Extract<PortableSettingsReply, { status: 'selected' }>
type PackagePreview = Pick<Extract<PortableSettingsReply, { status: 'preview' }>, 'status' | 'sourceId' | 'homeGameIds' | 'homeGameSelected'>
// 选择器可被主动取消；IPC 拒绝或缺失回执均不能打开验证对话框。
type PackageFailure = { status: 'cancelled' | 'failed' | 'stale' } | null | undefined
// 此声明仅在救援预加载脚本内可见，不为主页面增加全局端口。
declare const ssmt4Rescue: {
  language: Language
  labels: Record<string, string>
  diagnostic: Readonly<Record<string, string | number | null>>
  retry(): Promise<boolean>
  choosePackage(): Promise<SelectedPackage | PackageFailure>
  verifyPackage(candidate: string, code: string): Promise<PackagePreview | PackageFailure>
  discardPackage(candidate: string): Promise<unknown>
}

// 从同一隔离世界取得只读端口；独立页面本身仍禁用所有脚本。
window.addEventListener('DOMContentLoaded', () => {
  const { language, labels, diagnostic, retry, choosePackage, verifyPackage, discardPackage } = ssmt4Rescue
  // 固定控件都来自本地 HTML，标记缺失时不启动缺少确认步骤的交互。
  function find<K extends keyof HTMLElementTagNameMap>(tag: K, id: string) {
    const node = document.querySelector<HTMLElementTagNameMap[K]>(`${tag}#rescue-${id}`)
    if (!node) throw new Error(id)
    return node
  }
  const modal = find('dialog', 'confirmation')
  const confirm = find('button', 'confirm')
  const label = (key: string) => labels[key] ?? key
  document.documentElement.lang = language
  document.title = label('desktop.startupRescue.title')
  for (const node of document.querySelectorAll<HTMLElement>('[data-label]')) {
    node.textContent = label(`desktop.startupRescue.${node.dataset.label}`)
  }
  find('pre', 'diagnostic').textContent = JSON.stringify(diagnostic, null, 2)
  // 只有真实点击能进入重试确认，页面脚本不能代为提交回执。
  find('button', 'retry').addEventListener('click', event => { if (event.isTrusted) modal.showModal() })
  find('button', 'cancel').addEventListener('click', () => modal.close())
  confirm.addEventListener('click', async event => {
    if (!event.isTrusted || !modal.open) return
    confirm.disabled = true
    // 主进程确认后会退出；只有失败时才恢复按钮，不向页面转发 IPC 细节。
    if (await retry()) return
    confirm.disabled = false
    find('p', 'error').hidden = false
  })

  const portable = (key: string, fields: Record<string, string> = {}) =>
    label(`dataRecovery.portable.${key}`).replace(/\{(\w+)\}/g, (placeholder, name: string) => fields[name] ?? placeholder)
  for (const node of document.querySelectorAll<HTMLElement>('[data-portable-label]')) {
    if (node.dataset.portableLabel) node.textContent = portable(node.dataset.portableLabel)
  }
  const choose = find('button', 'portable-open')
  const status = find('p', 'portable-status')
  const view = find('dialog', 'portable-dialog')
  const form = find('form', 'portable-form')
  const input = find('input', 'portable-code')
  const verify = find('button', 'portable-verify')
  const error = find('p', 'portable-error')
  const preview = find('pre', 'portable-preview')
  const close = find('button', 'portable-close')
  let candidate: string | undefined
  // 只保存主进程发放的短期标识，文件的路径和正文始终留在主进程。
  choose.addEventListener('click', async event => {
    if (!event.isTrusted || choose.disabled || view.open) return
    choose.disabled = true
    status.hidden = true
    const reply = await choosePackage()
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
    // 页面只控制按钮可用性，恢复码是否匹配由后端核验。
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
    const reply = await verifyPackage(candidate, code)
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
      if (candidate) void discardPackage(candidate)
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
