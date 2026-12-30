/**
 * 页签高亮的滑动指示块。
 *
 * 同一层级的页签（左侧导航 / 二级分段页签 / 三级文字页签 / 单选 chips）切换时，
 * 高亮不再"旧项瞬间灭、新项瞬间亮"，而是一个色块（或下划线）平滑滑到新位置。
 *
 * 做法：在容器里塞一个绝对定位的指示块，位置/尺寸跟随当前带 `.on` 的直接子按钮，
 * 用 transform + width/height 过渡；文字颜色由 CSS 过渡负责。
 * 容器本身的 `.on` 样式只保留文字颜色（背景/边框由指示块画），见 SettingsApp.vue 样式。
 *
 * 自动挂载：`installGlide()` 扫描 `.nav` / `.seg` / `.chips`（不含 .partchips，
 * 那是多选开关），并用 MutationObserver 挂上之后新出现的容器。
 */

interface Host {
  el: HTMLElement
  ind: HTMLElement
  line: boolean
  ro: ResizeObserver | null
  mo: MutationObserver | null
  raf: number
  timers: number[]
  /** 当前是否已经放好位置（第一次落位不做滑动，直接淡入） */
  placed: boolean
}

const HOST_SEL = '.nav, .seg, .chips:not(.partchips)'
const EASE = 'cubic-bezier(0.22, 0.72, 0.28, 1)'

const hosts = new WeakSet<Element>()

function isHost(el: Element): el is HTMLElement {
  return el instanceof HTMLElement && el.matches(HOST_SEL) && !el.closest('.glide-skip')
}

function makeIndicator(line: boolean, radius: string): HTMLElement {
  const d = document.createElement('span')
  d.className = 'glide-ind'
  d.setAttribute('aria-hidden', 'true')
  Object.assign(d.style, {
    position: 'absolute',
    left: '0',
    top: '0',
    width: '0px',
    height: line ? '2px' : '0px',
    pointerEvents: 'none',
    zIndex: '0',
    opacity: '0',
    borderRadius: line ? '1px' : radius,
    background: line
      ? 'rgb(var(--acc-rgb, 127, 212, 255))'
      : 'rgba(var(--acc-rgb, 127, 212, 255), 0.17)',
    boxShadow: line
      ? 'none'
      : 'inset 0 0 0 1px rgba(var(--acc-rgb, 127, 212, 255), 0.5)',
    transition: `transform 240ms ${EASE}, width 240ms ${EASE}, height 240ms ${EASE}, opacity 160ms ease`,
    willChange: 'transform, width, height',
  })
  return d
}

function directButtons(el: HTMLElement): HTMLButtonElement[] {
  const out: HTMLButtonElement[] = []
  for (const n of Array.from(el.children)) {
    if (n instanceof HTMLButtonElement) out.push(n)
  }
  return out
}

function hide(h: Host): void {
  h.ind.style.opacity = '0'
}

function measure(h: Host): void {
  const on = directButtons(h.el).filter((b) => b.classList.contains('on'))
  // 同时亮多个（非单选容器）或没有选中项：不画指示块
  if (on.length !== 1) {
    hide(h)
    return
  }
  const b = on[0]
  // 容器/按钮不可见（display:none）时量不出来，先藏起来等 ResizeObserver 叫醒
  if (!b.offsetWidth || !b.offsetHeight) {
    hide(h)
    return
  }
  const x = b.offsetLeft
  const w = b.offsetWidth
  const y = h.line ? b.offsetTop + b.offsetHeight - 1 : b.offsetTop
  const hh = h.line ? 2 : b.offsetHeight

  const s = h.ind.style
  if (!h.placed) {
    // 首帧直接落位，不播"从左上角滑过来"的动画
    s.transition = 'none'
    s.transform = `translate(${x}px, ${y}px)`
    s.width = `${w}px`
    s.height = `${hh}px`
    s.opacity = '1'
    void h.ind.offsetWidth
    s.transition = `transform 240ms ${EASE}, width 240ms ${EASE}, height 240ms ${EASE}, opacity 160ms ease`
    h.placed = true
    return
  }
  s.transform = `translate(${x}px, ${y}px)`
  s.width = `${w}px`
  s.height = `${hh}px`
  s.opacity = '1'
}

function schedule(h: Host, delays: number[] = [0, 80, 260]): void {
  if (h.raf) cancelAnimationFrame(h.raf)
  h.raf = requestAnimationFrame(() => {
    h.raf = 0
    measure(h)
  })
  for (const d of delays) {
    if (!d) continue
    const id = window.setTimeout(() => {
      h.timers = h.timers.filter((t) => t !== id)
      measure(h)
    }, d)
    h.timers.push(id)
  }
}

function attach(el: HTMLElement): Host | null {
  if (hosts.has(el)) return null
  hosts.add(el)
  el.classList.add('glide-host')
  // 让指示块（z-index:0）和按钮（z-index:1）在同一个层叠上下文里比较
  if (getComputedStyle(el).position === 'static') el.style.position = 'relative'
  el.style.isolation = 'isolate'

  const line = el.classList.contains('lv3')
  const radius = el.classList.contains('seg') ? '6px' : '7px'
  const ind = makeIndicator(line, radius)
  el.appendChild(ind)

  const h: Host = { el, ind, line, ro: null, mo: null, raf: 0, timers: [], placed: false }

  // 按钮尺寸/位置变化：窗口缩放、字体加载、flex 重排、页签文字变化
  if (typeof ResizeObserver !== 'undefined') {
    h.ro = new ResizeObserver(() => schedule(h, [0, 80]))
    h.ro.observe(el)
    for (const b of directButtons(el)) h.ro.observe(b)
  }
  if (typeof MutationObserver !== 'undefined') {
    h.mo = new MutationObserver((muts) => {
      // 指示块自己的样式变化不算（否则 schedule → measure → 改样式 → 再触发，死循环）
      const real = muts.some((m) => m.target !== ind && !(m.target instanceof Node && ind.contains(m.target)))
      if (!real) return
      // 新增/删除了按钮时补观察
      if (h.ro) for (const b of directButtons(el)) h.ro.observe(b)
      schedule(h)
    })
    h.mo.observe(el, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ['class', 'style', 'hidden'],
      characterData: true,
    })
  }
  // 初始尺寸要等字体/布局稳定
  schedule(h, [0, 80, 260])
  return h
}

/**
 * 安装自动挂载，返回卸载函数（断开所有 observer、移除指示块）。
 * SettingsApp 挂载时调一次即可。
 */
export function installGlide(root: ParentNode = document.body): () => void {
  const list = new Set<Host>()

  const scan = (node: ParentNode): void => {
    const found: HTMLElement[] = []
    if (node instanceof HTMLElement && isHost(node)) found.push(node)
    if ('querySelectorAll' in node) {
      node.querySelectorAll(HOST_SEL).forEach((n) => {
        if (isHost(n)) found.push(n)
      })
    }
    for (const el of found) {
      const h = attach(el)
      if (h) list.add(h)
    }
  }
  scan(root)

  const rootMo = new MutationObserver((muts) => {
    for (const m of muts) {
      for (const n of Array.from(m.addedNodes)) {
        if (n instanceof HTMLElement) scan(n)
      }
      // 容器自身新加了类（例如动态套上 .chips）时补挂
      if (m.type === 'attributes' && m.target instanceof HTMLElement && isHost(m.target)) {
        const h = attach(m.target)
        if (h) list.add(h)
      }
    }
  })
  rootMo.observe(root instanceof Node ? root : document.body, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ['class'],
  })

  return () => {
    rootMo.disconnect()
    for (const h of list) {
      h.ro?.disconnect()
      h.mo?.disconnect()
      if (h.raf) cancelAnimationFrame(h.raf)
      for (const t of h.timers) clearTimeout(t)
      h.ind.remove()
      hosts.delete(h.el)
    }
    list.clear()
  }
}
