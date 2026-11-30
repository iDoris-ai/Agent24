import { useEffect, useRef, type RefObject } from 'react'

// 模态层：对话框用。打开时背景不可操作、焦点不出面板、Esc 只关最上面一层，
// 关上后焦点回到打开前的位置。
// 内嵌页面（知识库、创作）是盖在界面之上的原生视图，CSS 压不住，所以有模态层时由 embedRect 把它们移出窗口。

const layers: HTMLElement[] = []
const listeners = new Set<() => void>()
const background: { element: HTMLElement; inert: boolean }[] = []

/** 层数一变就重来：先还原背景，再按最上面一层重设。层不一定按打开的倒序关，不能各存各的快照。 */
function changed(): void {
  for (const { element, inert } of background.splice(0)) element.inert = inert
  // 沿路每一层的兄弟都设为 inert，面板留在原来的位置（主题变量照常继承）
  for (let branch = layers[layers.length - 1]; branch && branch !== document.body && branch.parentElement; branch = branch.parentElement) {
    for (const sibling of branch.parentElement.children) {
      if (sibling !== branch && sibling instanceof HTMLElement) {
        background.push({ element: sibling, inert: sibling.inert })
        sibling.inert = true
      }
    }
  }
  for (const listener of [...listeners]) listener()
}

/** 模态层打开或全部关上时通知，返回取消订阅。 */
export function onModalChange(listener: () => void): () => void {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

export const modalOpen = (): boolean => layers.length > 0

/** 内嵌原生视图该放的位置：有模态层时横向移出窗口，大小不变（页面不重排）。 */
export function embedRect(el: HTMLElement): { x: number; y: number; width: number; height: number } {
  const rect = el.getBoundingClientRect()
  return { x: rect.x + (layers.length > 0 ? 20_000 : 0), y: rect.y, width: rect.width, height: rect.height }
}

const FOCUSABLE = 'a[href], button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])'

/** `root` 是整层（含遮罩），`initial` 是打开时的焦点。 */
export function useModal(active: boolean, root: RefObject<HTMLElement>, initial: RefObject<HTMLElement>, onClose: () => void): void {
  const close = useRef(onClose)
  close.current = onClose
  // 打开前的焦点在渲染时取：面板里的 autoFocus 在提交时就把焦点拿走了
  const back = useRef<Element | null>(null)
  const wasActive = useRef(false)
  if (active && !wasActive.current) back.current = document.activeElement
  wasActive.current = active
  useEffect(() => {
    const layer = root.current
    if (!active || !layer) return
    const returnTo = back.current
    layers.push(layer)
    changed()
    const top = () => layers[layers.length - 1] === layer
    const contain = (event: FocusEvent) => {
      if (top() && event.target instanceof Node && !layer.contains(event.target)) initial.current?.focus()
    }
    const onKey = (event: KeyboardEvent) => {
      if (!top() || event.isComposing) return
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        close.current()
        return
      }
      if (event.key !== 'Tab') return
      const items = [...layer.querySelectorAll<HTMLElement>(FOCUSABLE)]
      const at = items.indexOf(document.activeElement as HTMLElement)
      const edge = event.shiftKey ? at <= 0 : at === -1 ? !layer.contains(document.activeElement) : at === items.length - 1
      if (!edge) return
      event.preventDefault()
      ;(event.shiftKey ? items[items.length - 1] : items[0])?.focus()
    }
    document.addEventListener('focusin', contain)
    document.addEventListener('keydown', onKey, true)
    if (!layer.contains(document.activeElement)) initial.current?.focus()
    return () => {
      document.removeEventListener('focusin', contain)
      document.removeEventListener('keydown', onKey, true)
      layers.splice(layers.indexOf(layer), 1)
      changed()
      // 上面还有一层时焦点归它
      if (layers.length === 0 || layers[layers.length - 1].contains(returnTo)) {
        if (returnTo instanceof HTMLElement && returnTo.isConnected) returnTo.focus()
      }
    }
  }, [active, root, initial])
}
