// 按可见标签找操作；区分页面栏、任务行、确认框和通知里同名的按钮。
export function button(scope: ParentNode, label: string) {
  const match = [...scope.querySelectorAll('button')].find(element => element.textContent?.trim() === label)
  if (!match) throw new Error(`Missing button: ${label}`)
  return match
}

export function notice(text: string) {
  // Element Plus 的窗口通知挂载在页面容器外，弹窗通知则可能留在其内部。
  return [...document.querySelectorAll<HTMLElement>('.el-notification.app-feedback')]
    .find(element => element.textContent?.includes(text))
}

export function readText(scope: ParentNode, selector: string) {
  return [...scope.querySelectorAll(selector)].map(element => element.textContent?.trim())
}
