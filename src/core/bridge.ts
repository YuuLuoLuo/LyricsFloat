/**
 * 平台桥接层。
 *
 * 浏览器里跑时全部退化为 no-op：页面背景当作壁纸，玻璃用 backdrop-filter 模拟，
 * 不装 Rust 也能预览观感。Tauri 下磨砂与穿透完全由 Rust 主导。
 */

import type { AppSettings, CustomSourceConfig, NcmEnhanceSettings } from './store'
import type { LyricDoc } from './types'

export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

type Invoker = <T = unknown>(cmd: string, args?: Record<string, unknown>) => Promise<T>

let invoker: Invoker | null = null

async function call<T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T | null> {
  if (!isTauri) return null
  try {
    if (!invoker) {
      const mod = await import('@tauri-apps/api/core')
      invoker = mod.invoke as Invoker
    }
    return await invoker<T>(cmd, args)
  } catch (err) {
    console.warn(`[bridge] ${cmd} failed`, err)
    void logLine('WARN', `命令失败：${cmd} → ${String(err)}`)
    return null
  }
}

export interface LyricPayload {
  lrc: string
  trans: string
  yrc: string
  source: string
  source_id: string
  matched_title: string
  matched_artist: string
}

/** 传给 Rust 的词源项。数组顺序 = 优先级 */
export interface LyricSourceSpec {
  id: string
  kind: string
  path: string
  name?: string
  custom?: CustomSourceConfig
}

/** 手动匹配用的搜索关键词。给了就替代自动清洗的结果去搜 */
export interface Query {
  title: string
  artist: string
}

/** `sources` 是已启用、按优先级排好的词源；空数组 = 一个都没开 */
export function fetchLyric(
  title: string,
  artist: string,
  duration: number,
  sources: LyricSourceSpec[] = [],
  pick = '',
  query: Query | null = null,
) {
  return call<LyricPayload | null>('fetch_lyric', { title, artist, duration, sources, pick, query })
}

/** 自动匹配会用的关键词（Rust 清洗之后的）。切到「手动」时拿它预填输入框 */
export async function lyricTerms(title: string, artist: string): Promise<Query> {
  const r = await call<Query | null>('lyric_terms', { title, artist })
  return r ?? { title, artist }
}

/** 选一个本地歌词文件夹（系统文件夹选择器） */
export async function pickLyricFolder(): Promise<string> {
  return (await call<string | null>('pick_lyric_folder')) ?? ''
}

/** 一条歌词候选，设置页「歌词源」板块用 */
export interface LyricCandidate {
  source: string
  source_id: string
  title: string
  artist: string
  duration: number
  synced: boolean
  score: number
  /** 这条是不是最后真正用上的那条 */
  chosen: boolean
}

export interface CandidateBoard {
  /** 这份清单对应哪首（title\u0001artist） */
  track: string
  /**
   * 读清单那一刻正在播的那首（后端给，权威）。
   *
   * 别拿本窗口的 `runtime.trackTitle` 去比：设置窗慢半拍、标题差个空格都会
   * 让界面永远停在"正在换成这首歌的搜索结果…"。`track !== current` 就是旧清单。
   */
  current: string
  prefer: string
  items: LyricCandidate[]
}

/** 最近一次取词的候选清单。切歌后 Rust 那边会换掉，前端轮询即可。 */
export function lastCandidates() {
  return call<CandidateBoard | null>('last_candidates')
}

export interface CacheClearResult {
  files: number
  bytes: number
  dir: string
}

/** 清掉本地歌词缓存，下次播放重新联网匹配 */
export function clearLyricCache() {
  return call<CacheClearResult>('clear_lyric_cache')
}

/** 歌词缓存占用：几首、多大。设置页打开时问一次，不做实时刷新 */
export interface CacheInfo {
  files: number
  bytes: number
}

export function lyricCacheInfo() {
  return call<CacheInfo>('lyric_cache_info')
}

/** 改了上限之后立刻按新上限收一次，返回收完的占用 */
export function lyricCachePrune(limit: number) {
  return call<CacheInfo>('lyric_cache_prune', { limit })
}

/* ------------------------------------------------------------- 下载歌词 */

/** exe 同级 `歌词` 文件夹的绝对路径（Rust 侧会顺手建出来） */
export async function lyricOutDir(): Promise<string> {
  return (await call<string>('lyric_out_dir')) ?? ''
}

export async function openLyricOutDir(): Promise<boolean> {
  return (await call<boolean>('open_lyric_out_dir')) === true
}

/** 手输歌名搜一遍在线词源；不影响词板当前这首歌的候选 */
export async function searchLyrics(
  title: string,
  artist: string,
  duration = 0,
  sources: LyricSourceSpec[] = [],
): Promise<LyricCandidate[]> {
  return (await call<LyricCandidate[]>('search_lyrics', { title, artist, duration, sources })) ?? []
}

/**
 * 下载一条歌词到 `歌词` 文件夹，返回落盘路径。
 * `id` 传空串 = 由 Rust 按分数挑最好的一条。
 */
export async function downloadLyric(args: {
  title: string
  artist: string
  duration?: number
  sources?: LyricSourceSpec[]
  id?: string
  nameFmt?: string
  query?: Query | null
}): Promise<{ path?: string; error?: string }> {
  const {
    title,
    artist,
    duration = 0,
    sources = [],
    id = '',
    nameFmt = 'artist-title',
    query = null,
  } = args
  try {
    if (!isTauri) return { error: '浏览器预览里不能下载' }
    const mod = await import('@tauri-apps/api/core')
    const path = await mod.invoke<string>('download_lyric', {
      title,
      artist,
      duration,
      sources,
      id,
      fmt: nameFmt,
      query,
    })
    return { path }
  } catch (err) {
    void logLine('WARN', `歌词下载失败：${String(err)}`)
    return { error: String(err) }
  }
}

export interface NowPlayingInfo {
  title: string
  artist: string
  album: string
  duration: number
  position: number
  playing: boolean
}

/** 后开的窗口（设置页）拿不到 track-changed，挂载时主动问一次当前曲目 */
export function getNowPlaying() {
  return call<NowPlayingInfo | null>('now_playing')
}

/** 当前曲目的封面（data URL）。播放器没给封面时返回 null */
export function getCover() {
  return call<string | null>('now_cover')
}

/**
 * 设置锁定状态。
 *
 * `forced` 表示"这不是用户此刻的偏好"（游戏模式的自动锁定、启动时的还原），
 * Rust 会把它带回 `locked-changed` 事件，前端据此决定要不要写回设置 ——
 * 不区分的话，退出游戏后词板会一直锁着，或者反过来"锁了又忘"。
 */
export function setLocked(locked: boolean, forced = false) {
  return call('set_locked', { locked, forced })
}

export function toggleLocked() {
  return call<boolean>('toggle_lock_cmd')
}

export function setAlwaysOnTop(on: boolean) {
  return call('set_always_on_top', { on })
}

/** 尺寸 / 玻璃色一次性同步给原生层（高频调用，设置页里做了防抖） */
export function applyBoard(s: AppSettings) {
  return call('apply_board', {
    width: s.window.width,
    height: s.window.height,
    tint: s.glass.tint,
    alpha: s.glass.alpha,
  })
}

export function openSettings() {
  return call('open_settings')
}

export function closeSettingsWindow() {
  return call('close_settings')
}

export function quitApp() {
  return call('quit_app')
}

export function setDragging(on: boolean) {
  return call('set_dragging', { on })
}

/** 让词板临时显形一会儿（调宽高时看清面板边界），连续调用会把截止时间往后推 */
export function peekBoard(ms: number) {
  return call('peek_board', { ms })
}

export function getAutostart() {
  return call<boolean>('get_autostart')
}

export function setAutostart(enabled: boolean) {
  return call('set_autostart', { enabled })
}

/* --------------------------------------------------------- 字体与配置 */

/** 系统已安装字体（DirectWrite 枚举，浏览器环境下返回 null） */
export function listFonts() {
  return call<string[]>('list_fonts')
}

/** 设置文件的实际路径（exe 同目录优先，写不了就退到 APPDATA） */
export function settingsPath() {
  return call<string>('settings_path_cmd')
}

export function settingsLoadFile() {
  return call<string | null>('settings_load')
}

export function settingsSaveFile(json: string) {
  return call<string>('settings_save', { json })
}

/** 导出到桌面，返回写出的完整路径 */
export function settingsExportFile(json: string) {
  return call<string>('settings_export', { json })
}

/** 导出设置：弹系统的「另存为」让用户选位置，返回写出的路径（取消返回空串） */
export function settingsExportDialog(json: string) {
  return call<string>('settings_export_dialog', { json })
}

/** 导入设置：弹系统的「打开」让用户选文件，返回选中的路径（取消返回 null） */
export function settingsPickImport() {
  return call<string | null>('settings_pick_import')
}

/** 软件数据目录（设置、歌词缓存、日志都在它下面） */
export function dataDir() {
  return call<string>('data_dir_cmd')
}

/** 在资源管理器里打开数据目录 */
export function openDataDir() {
  return call<boolean>('open_data_dir')
}

/** 读一个备份文件（拖进窗口时用），返回文件文本 */
export function settingsImportFile(path: string) {
  return call<string | null>('settings_import_file', { path })
}

/** 文件被拖进窗口。注意窗口要开 dragDropEnabled，Tauri 才会发这个事件 */
export async function onFileDrop(cb: (paths: string[]) => void): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    return await getCurrentWindow().onDragDropEvent((e) => {
      if (e.payload.type === 'drop') cb(e.payload.paths)
    })
  } catch (err) {
    console.warn('[bridge] onFileDrop failed', err)
    return () => {}
  }
}

/* ------------------------------------------------------------- 关于页 */

export function appVersion() {
  return call<string>('app_version')
}

/** 这一版是不是诊断日志版（界面据此显示标记并提示导出日志） */
export async function logBuild(): Promise<boolean> {
  return (await call<boolean>('log_build')) ?? false
}

/** 交给系统默认浏览器打开（只放行 http(s)） */
export function openUrl(url: string) {
  return call('open_url', { url })
}

export interface UpdateInfo {
  current: string
  latest: string
  url: string
  notes: string
  published: string
  newer: boolean
}

/** 读 GitHub 最新 Release。失败时 command 会 reject，这里统一返回 null 由调用方提示 */
export async function checkUpdate(repo: string): Promise<{ info?: UpdateInfo; error?: string }> {
  if (!isTauri) return { error: '仅桌面版支持检查更新' }
  try {
    const mod = await import('@tauri-apps/api/core')
    const info = await mod.invoke<UpdateInfo>('check_update', { repo })
    return { info }
  } catch (err) {
    return { error: typeof err === 'string' ? err : '检查更新失败' }
  }
}

/* --------------------------------------------------------------- 窗口 */

export async function currentLabel(): Promise<string> {
  if (!isTauri) {
    return window.location.hash === '#settings' ? 'settings' : 'board'
  }
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    return getCurrentWindow().label
  } catch {
    return 'board'
  }
}

/**
 * 拖动窗口（词板 / 设置窗共用）。
 *
 * 刻意不用 tauri 的 startDragging：它底层是
 * `SendMessage(WM_NCLBUTTONDOWN, HTCAPTION)` 冒充"按住标题栏拖动"，
 * DWM 会画出一条标题栏帧并残留在屏幕上（点一下词板就冒出一条，
 * 要等下次 resize 才消失）。改成自己跟 pointermove 挪窗口，不碰非客户区。
 */
export async function startDragging(e?: PointerEvent): Promise<void> {
  if (!isTauri) return
  if (!e) return
  const target = e.currentTarget as HTMLElement | null
  try {
    target?.setPointerCapture(e.pointerId)
  } catch {
    /* 某些环境不支持指针捕获，窗口跟手会差一点，但不影响 */
  }
  const startX = e.screenX
  const startY = e.screenY
  let winX = 0
  let winY = 0
  const pos = await call<[number, number]>('window_logical_pos')
  if (!pos) return
  winX = pos[0]
  winY = pos[1]
  void call('set_dragging', { on: true })

  const onMove = (ev: PointerEvent) => {
    void call('move_window_logical', {
      x: winX + ev.screenX - startX,
      y: winY + ev.screenY - startY,
    })
  }
  const finish = () => {
    window.removeEventListener('pointermove', onMove)
    window.removeEventListener('pointerup', finish)
    window.removeEventListener('pointercancel', finish)
    try {
      target?.releasePointerCapture(e.pointerId)
    } catch {
      /* ignore */
    }
    void call('set_dragging', { on: false })
  }
  window.addEventListener('pointermove', onMove)
  window.addEventListener('pointerup', finish)
  window.addEventListener('pointercancel', finish)
}

export async function showSelf(): Promise<void> {
  if (!isTauri) return
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    const w = getCurrentWindow()
    await w.show()
    await w.setFocus()
  } catch (err) {
    console.warn('[bridge] show failed', err)
  }
}

export async function hideSelf(): Promise<void> {
  if (!isTauri) return
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    await getCurrentWindow().hide()
  } catch {
    /* ignore */
  }
}

export async function minimizeSelf(): Promise<void> {
  if (!isTauri) return
  try {
    // 走 Rust：tao 的 minimize() 在无边框 + 透明窗口上会让窗口直接"消失"
    // （没有任务栏按钮），后端会先补齐窗口样式位再最小化
    await call<void>('minimize_settings')
  } catch {
    /* ignore */
  }
}

/**
 * 前端日志：Rust 那边看不到界面层的失败（IPC、解析、DOM），
 * 统一走这个命令写进同一份内存日志。
 */
export async function logLine(level: 'INFO' | 'WARN' | 'ERROR', msg: string): Promise<void> {
  if (!isTauri) return
  try {
    const mod = await import('@tauri-apps/api/core')
    await mod.invoke('log_line', { level, msg })
  } catch {
    /* 记日志失败就沉默，绝不递归 */
  }
}

/** 导出内存日志到软件目录，返回写出的路径（失败返回空串） */
export async function exportLog(): Promise<string> {
  if (!isTauri) return ''
  try {
    const mod = await import('@tauri-apps/api/core')
    return (await mod.invoke<string>('export_log')) || ''
  } catch (err) {
    console.warn('[bridge] export_log failed', err)
    return ''
  }
}

/** 系统里所有能读到播放信息的播放器 */
export interface PlayerInfo {
  id: string
  name: string
  playing: boolean
}

export async function listPlayers(): Promise<PlayerInfo[]> {
  if (!isTauri) return []
  const res = await call<PlayerInfo[]>('list_players')
  return res ?? []
}

/** 指定播放来源播放器；空串 = 自动 */
export async function setPlayerPref(id: string): Promise<void> {
  await call('set_player_pref', { id })
}

/** 锁定已选择的播放器：true = 它不在时也不退回自动 */
export async function setPlayerPin(pin: boolean): Promise<void> {
  await call('set_player_pin', { pin })
}

/** 实验性：音频检测辅助验证（读目标播放器音频会话电平，帮助判断缓冲/卡顿） */
export async function setAudioProbe(on: boolean): Promise<void> {
  await call('set_audio_probe', { on })
}

/** 标题清洗开关：true = 清洗后搜索；false = 原样用播放器报的歌名/歌手 */
export async function setTitleClean(on: boolean): Promise<void> {
  await call('set_title_clean', { on })
}

/** 自定义源测试：返回的阶段信息与预览（「测试」按钮用） */
export interface CustomTestCandidate {
  id: string
  title: string
  artist: string
  duration: number
  score: number
}

export interface CustomTestResult {
  ok: boolean
  stage: string
  message: string
  searchUrl: string
  lyricUrl: string
  total: number
  candidates: CustomTestCandidate[]
  usedTitle: string
  usedArtist: string
  lines: number
  preview: string[]
}

/** 导出自定义词源：弹「另存为」写出 json，返回路径；取消返回空串 */
export async function exportCustomSources(
  json: string,
  file = 'LyricsFloat自定义词源.json',
): Promise<string> {
  if (!isTauri) return ''
  return (await call<string>('custom_sources_export', { json, file })) ?? ''
}

/** 选一个自定义词源 json 文件（系统打开对话框），返回路径 */
export async function pickCustomSourcesImport(): Promise<string> {
  if (!isTauri) return ''
  return (await call<string>('custom_sources_pick_import')) ?? ''
}

/** 按配置真实跑一遍「搜索 → 取最佳候选歌词」，给自定义源弹窗的测试按钮用 */
export async function customSourceTest(
  name: string,
  config: CustomSourceConfig,
  title: string,
  artist: string,
  duration = 0,
): Promise<CustomTestResult | null> {
  if (!isTauri) return null
  return call<CustomTestResult>('custom_source_test', { name, config, title, artist, duration })
}

/** 无播放时关闭词板：true = 把词板窗口整个藏起来 */
export async function setBoardParked(parked: boolean): Promise<void> {
  await call('set_board_parked', { parked })
}

/** 背景常显：锁定或鼠标离开时也保留玻璃背景（不可交互） */
export async function setGlassAlways(on: boolean): Promise<void> {
  await call('set_glass_always', { on })
}

/** 只换玻璃颜色（换歌取色时用，不碰窗口尺寸，避免重排闪烁） */
export async function setGlassColor(tint: string, alpha: number): Promise<void> {
  await call('set_glass_color', { tint, alpha })
}

/** 整窗不透明度 1~255（游戏模式用）。255 = 恢复完全不透明 */
export async function setBoardAlpha(alpha: number): Promise<void> {
  await call('set_board_alpha', { alpha })
}

/* --------------------------------------------------------------- 媒体控制 */

/**
 * 播放 / 暂停。按**目标状态**发命令（不是 toggle）：播放器自己缓存的播放状态
 * 可能和实际脱节，toggle 会按错误缓存取反、返回成功却什么也没做。
 */
export async function mediaSet(playing: boolean): Promise<boolean> {
  return (await call<boolean>('media_set', { playing })) ?? false
}

export async function mediaNext(): Promise<boolean> {
  return (await call<boolean>('media_next')) ?? false
}

export async function mediaPrev(): Promise<boolean> {
  return (await call<boolean>('media_prev')) ?? false
}

/** 跳转进度（秒） */
export async function mediaSeek(position: number): Promise<boolean> {
  return (await call<boolean>('media_seek', { position })) ?? false
}

/**
 * 锁定时媒体控件是否可点。
 *
 * 开启后窗口不再整体穿透，改由窗口过程按控件矩形放行
 * （其余区域返回 HTTRANSPARENT，点击照常落到下面的窗口上）。
 */
export async function setMediaClickable(on: boolean): Promise<void> {
  await call('set_media_clickable', { on })
}

/**
 * 锁定可点时的防误触延迟（毫秒）。
 *
 * 光标要在词板上停够这么久，点击才真的落到控件上；0 = 不延迟。
 */
export async function setClickDelay(ms: number): Promise<void> {
  await call('set_click_delay', { ms })
}

/** 暂停隐藏的悬停恢复：on 关掉时不检测；dwellMs 是悬停多久才恢复 */
export async function setPauseHover(on: boolean, dwellMs: number): Promise<void> {
  await call('set_pause_hover', { on, dwellMs })
}

/** 上报控件在窗口内的物理像素矩形（按钮栏 + 进度条），供 WM_NCHITTEST 判断 */
export async function setMediaRects(rects: [number, number, number, number][]): Promise<void> {
  await call('set_media_rects', { rects })
}

const POS_KEY = 'lyricsfloat.pos'
/** 改名前的键，读到就当新键用并迁过去 */
const POS_KEY_OLD = 'lyricboard.pos'

function readPos(): string | null {
  try {
    const raw = localStorage.getItem(POS_KEY)
    if (raw) return raw
    const old = localStorage.getItem(POS_KEY_OLD)
    if (old) {
      localStorage.setItem(POS_KEY, old)
      localStorage.removeItem(POS_KEY_OLD)
      return old
    }
  } catch {
    /* ignore */
  }
  return null
}

/** 记住词板位置：拖动结束后写盘，启动时还原 */
export async function savePosition(): Promise<void> {
  if (!isTauri) return
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    const p = await getCurrentWindow().outerPosition()
    localStorage.setItem(POS_KEY, JSON.stringify({ x: p.x, y: p.y }))
  } catch {
    /* ignore */
  }
}

export async function restorePosition(): Promise<boolean> {
  if (!isTauri) return false
  const raw = readPos()
  if (!raw) return false
  try {
    const { x, y } = JSON.parse(raw) as { x: number; y: number }
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    const { PhysicalPosition } = await import('@tauri-apps/api/dpi')
    await getCurrentWindow().setPosition(new PhysicalPosition(Math.round(x), Math.round(y)))
    return true
  } catch {
    return false
  }
}

/**
 * 把词板挪回主屏顶部居中 —— 拖出屏幕外之后唯一的找回入口。
 * 后端负责搬窗口并显形一下，这里把新位置写进记忆，免得下次启动又跳回原地。
 */
export async function resetBoardPosition(): Promise<boolean> {
  if (!isTauri) return false
  const pos = await call<[number, number] | null>('reset_board_position')
  if (!Array.isArray(pos) || pos.length !== 2) return false
  try {
    localStorage.setItem(POS_KEY, JSON.stringify({ x: pos[0], y: pos[1] }))
  } catch {
    /* ignore */
  }
  return true
}

export async function onMoved(cb: () => void): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    return await getCurrentWindow().onMoved(cb)
  } catch {
    return () => {}
  }
}

/* --------------------------------------------------------------- 事件 */

/** 游戏模式命中的前台程序 */
export interface GamePayload {
  on: boolean
  path: string
  name: string
  /** 这个程序要求"开启时关闭词板" */
  hide: boolean
}

/** 更新下载进度 */
export interface UpdateProgress {
  received: number
  total: number
  percent: number
}

/** 锁定事件：`forced` = 这次变化不是用户操作的（游戏模式 / 启动还原） */
export interface LockPayload {
  locked: boolean
  forced: boolean
}

export interface NativeHandlers {
  onReveal?: (on: boolean) => void
  onPauseHover?: (on: boolean) => void
  onLocked?: (e: LockPayload) => void
  onOpenSettings?: () => void
  onTrackChanged?: (p: unknown) => void
  onTick?: (p: unknown) => void
  onStopped?: () => void
  onGameMode?: (p: GamePayload) => void
  onViz?: (p: VizFrame) => void
  onUpdateProgress?: (p: UpdateProgress) => void
  /** 托盘菜单里的开关意图：'board' | 'tray' */
  onTrayToggle?: (what: string) => void
}

export async function listenNative(h: NativeHandlers): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { listen } = await import('@tauri-apps/api/event')
    const offs = [
      await listen<boolean>('hover-changed', (e) => h.onReveal?.(e.payload)),
      await listen<boolean>('pause-hover', (e) => h.onPauseHover?.(e.payload)),
      await listen<LockPayload>('locked-changed', (e) => h.onLocked?.(e.payload)),
      await listen('open-settings', () => h.onOpenSettings?.()),
      await listen('track-changed', (e) => h.onTrackChanged?.(e.payload)),
      await listen('player-tick', (e) => h.onTick?.(e.payload)),
      await listen('player-stopped', () => h.onStopped?.()),
      await listen<GamePayload>('game-mode', (e) => h.onGameMode?.(e.payload)),
      await listen<VizFrame>('viz', (e) => h.onViz?.(e.payload)),
      await listen<UpdateProgress>('update-progress', (e) => h.onUpdateProgress?.(e.payload)),
      // 托盘右键里点的「歌词面板 / 任务栏歌词」开关：菜单只发意图，状态归设置
      await listen<string>('tray-toggle', (e) => h.onTrayToggle?.(e.payload)),
    ]
    return () => offs.forEach((fn) => fn())
  } catch (err) {
    console.warn('[bridge] listenNative failed', err)
    return () => {}
  }
}

/** 音频可视化的一帧：`b` 是各段能量（0~255），`lv` 是总电平 */
export interface VizFrame {
  b: number[]
  lv: number
}

/** 把可视化配置下发给 Rust。关掉时 enabled=false，采集线程会自己退出并释放设备。 */
export function vizConfigure(cfg: {
  enabled: boolean
  pauseInGame: boolean
  bands: number
  spectrum: boolean
  soft: boolean
}) {
  return call<void>('viz_configure', { cfg })
}

/** 任务栏歌词的定位结果 */
export interface TrayPlacement {
  x: number
  y: number
  width: number
  height: number
  mode: string
  fallback: boolean
}

/**
 * 下发任务栏歌词配置。enabled=false 时窗口隐藏（下次开启会重新创建）。
 * 返回这次摆在哪儿，设置页可以据此提示"没地方放"。
 */
export function trayApply(cfg: {
  enabled: boolean
  maxWidth: number
  pad: number
  minWidth: number
  autoAvoid: boolean
  position: string
  offsetX: number
  offsetY: number
  debug: boolean
  hideIdle: boolean
  pauseHide: boolean
  pauseDelayMs: number
  fontFamily: string
  fontSize: number
  fontWeight: number
  color: string
  backdrop: boolean
  backdropColor: string
  backdropHover: boolean
  backdropOpacity: number
  align: string
  scroll: string
  anim: string
  animDir: string
  lines: string
  cover: boolean
  coverSide: string
  infoPos: string
  media: boolean
  showLyric: boolean
  showTitle: boolean
  showArtist: boolean
  noLyric: string
  transSecond: boolean
  colorMode: string
}) {
  return call<TrayPlacement | null>('tray_apply', { cfg })
}

/* ------------------------------------------------------- 后端歌词引擎 */

export interface LyricState {
  track: { title: string; artist: string; album: string; app: string; duration: number }
  doc: LyricDoc | null
  source: string
  source_id: string
  notice: string
  loading: boolean
  fetching: boolean
  ncm_active: boolean
  playing: boolean
  position: number
  kind: string
  cover: { data_url: string; color: string; key: string }
}

export function lyricStateGet(): Promise<LyricState | null> {
  return call<LyricState | null>('lyric_state_get')
}

export async function listenLyricState(cb: (s: LyricState) => void): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { listen } = await import('@tauri-apps/api/event')
    return await listen<LyricState>('lyric-state', (e) => cb(e.payload))
  } catch {
    return () => {}
  }
}

export async function lyricEngineConfigure(cfg: unknown): Promise<void> {
  await call<void>('lyric_engine_configure', { cfg })
}

export async function lyricEngineReload(): Promise<void> {
  await call<void>('lyric_engine_reload')
}

/** 面板总开关变化（Rust 据此决定词板 WebView 是否挂起） */
export async function boardEnabledChanged(on: boolean): Promise<void> {
  await call<void>('board_enabled_changed', { on })
}

export async function boardHideIdleChanged(hide: boolean): Promise<void> {
  await call<void>('board_hide_idle_changed', { hide })
}

/** 两个总开关的权威状态（托盘直接切换后，前端挂载时同步） */
export async function togglesGet(): Promise<[boolean, boolean] | null> {
  return call<[boolean, boolean] | null>('toggles_get')
}

/** 托盘直接切换两个总开关后 Rust 推的事件 */
export async function listenTogglesChanged(
  cb: (boardOn: boolean, trayOn: boolean) => void,
): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { listen } = await import('@tauri-apps/api/event')
    return await listen<[boolean, boolean]>('toggles-changed', (e) => {
      const p = e.payload
      if (Array.isArray(p)) cb(!!p[0], !!p[1])
    })
  } catch {
    return () => {}
  }
}

/** 换一句歌词时调一次：重新识别任务栏空档并归位 */
export function trayReposition() {
  return call<TrayPlacement | null>('tray_reposition')
}

/** 只切任务栏歌词总开关（不重发整份配置）：关掉会拆窗口释放内存 */
export function traySetEnabled(on: boolean) {
  return call<TrayPlacement | null>('tray_set_enabled', { on })
}

/** 设置窗每次从托盘唤出都会发一次，用来重播入场动画 */
export async function listenSettingsShown(cb: () => void): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { listen } = await import('@tauri-apps/api/event')
    return await listen('settings-shown', () => cb())
  } catch {
    return () => {}
  }
}

/** 让右键菜单的「已开/已关」文案跟设置保持一致 */
export function trayMenuState(boardOn: boolean, trayOn: boolean) {
  return call<void>('tray_menu_state', { boardOn, trayOn })
}

/* ------------------------------------------------------------ 网易云增强（BetterNCM 数据桥） */

export interface NcmStatus {
  installed: boolean
  file_exists: boolean
  enabled: boolean
  connected: boolean
  data_bridge_on: boolean
  active: boolean
  playing: boolean
  plugin_version: string
  plugin_installed_version: string
  plugin_latest_version: string
  plugin_update_available: boolean
  ncm_version: string
  bn_version: string
  plugin_dir: string
  plugin_path: string
  status: string
  lyric_status: string
  track_title: string
  track_artist: string
  /** 插件安装/更新当前阶段：'' / downloading / verifying / installing */
  install_stage: string
}

export interface NcmEnvInfo {
  ncm_found: boolean
  ncm_path: string
  ncm_version: string
  bn_found: boolean
  bn_version: string
  plugin_dir: string
}

export interface NcmInstallResult {
  ok: boolean
  need_dir: boolean
  message: string
  plugin_dir: string
  plugin_path: string
  plugin_version: string
  ncm_version: string
  bn_version: string
}

export interface NcmConfigureResult {
  file_exists: boolean
  installed: boolean
}

export interface NcmLyricInfo {
  active: boolean
  song_id: string
  status: 'inactive' | 'loading' | 'ready' | 'pure' | 'fail' | string
  lrc: string
  trans: string
  yrc: string
  pure_music: boolean
  title: string
  artist: string
}

export async function ncmConfigure(n: NcmEnhanceSettings): Promise<NcmConfigureResult | null> {
  if (!isTauri) return null
  return call<NcmConfigureResult>('ncm_configure', {
    enabled: n.enabled,
    installed: n.installed,
    pluginDir: n.pluginDir,
    pluginPath: n.pluginPath,
  })
}

export async function ncmStatus(): Promise<NcmStatus | null> {
  if (!isTauri) return null
  return call<NcmStatus>('ncm_status')
}

export async function ncmDetectEnv(): Promise<NcmEnvInfo | null> {
  if (!isTauri) return null
  return call<NcmEnvInfo>('ncm_detect_env')
}

/** 打开设置时刷新最新插件版本（Rust 侧 30 秒节流）；force=true 时强制联网（手动检查更新） */
export async function ncmCheckUpdate(force = false): Promise<NcmStatus | null> {
  if (!isTauri) return null
  return call<NcmStatus>('ncm_check_update', { force })
}

/** 设置窗口当前是否可见（隐藏启动时避免做无谓的联网检查） */
export async function settingsWindowVisible(): Promise<boolean> {
  if (!isTauri) return true
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    return await getCurrentWindow().isVisible()
  } catch {
    return false
  }
}

export async function ncmInstallPlugin(dir?: string): Promise<NcmInstallResult | null> {
  if (!isTauri) return null
  return call<NcmInstallResult>('ncm_install_plugin', { dir: dir ?? null })
}

export async function ncmPickPluginDir(): Promise<string> {
  if (!isTauri) return ''
  return (await call<string>('ncm_pick_plugin_dir')) ?? ''
}

export async function ncmPluginLocation(path: string): Promise<boolean> {
  if (!isTauri) return false
  return (await call<boolean>('ncm_plugin_location', { path })) ?? false
}

export async function ncmLyricInfo(): Promise<NcmLyricInfo | null> {
  if (!isTauri) return null
  return call<NcmLyricInfo>('ncm_lyric_info')
}

export async function ncmReportLyric(songId: string, status: string): Promise<void> {
  if (!isTauri) return
  await call('ncm_report_lyric', { songId, status })
}

/** 订阅更新下载进度（设置页单独用，不走 listenNative） */
export async function listenUpdateProgress(
  cb: (p: UpdateProgress) => void,
): Promise<() => void> {
  if (!isTauri) return () => {}
  try {
    const { listen } = await import('@tauri-apps/api/event')
    return await listen<UpdateProgress>('update-progress', (e) => cb(e.payload))
  } catch {
    return () => {}
  }
}

/* ------------------------------------------------------------- 游戏模式 */

export interface ForegroundInfo {
  path: string
  name: string
  title: string
}

/** 推一份标记列表给 Rust（它在后台盯前台窗口） */
export function gameSetMarked(
  marked: string[],
  hide: string[],
  trayHide: string[] = [],
): Promise<void> {
  return call<void>('game_set_marked', { marked, hide, trayHide }).then(() => undefined)
}

/** 当前前台窗口属于哪个程序；拿不到时返回 null */
export function gameForeground(): Promise<ForegroundInfo | null> {
  return call<ForegroundInfo | null>('game_foreground') as Promise<ForegroundInfo | null>
}

/** 当前有可见窗口的程序（下拉列表用） */
export function gameListProcesses(): Promise<ForegroundInfo[]> {
  return call<ForegroundInfo[]>('game_list_processes').then((v) => v ?? [])
}

/** 打开文件对话框选一个 exe；取消时返回空串 */
export async function pickExePath(): Promise<string> {
  return (await call<string | null>('pick_exe_path')) ?? ''
}

export function gameIsOn(): Promise<boolean> {
  return call<boolean>('game_is_on').then((v) => v === true)
}

/* --------------------------------------------------------------- 更新 */

/** 已下载待装的安装包 */
export interface UpdateReady {
  path: string
  version: string
}

/**
 * 下载最新版 exe；失败时返回 error（网络问题居多）。
 * `expected` 是界面上显示的最新版本号，下完由 Rust 核对，对不上就删掉重来。
 */
export async function downloadUpdate(
  expected?: string,
  segments?: number,
): Promise<{ path?: string; error?: string }> {
  try {
    if (!isTauri) return { error: '浏览器预览里不能更新' }
    const mod = await import('@tauri-apps/api/core')
    const path = await mod.invoke<string>('update_download', {
      expected: expected || null,
      segments: segments ?? null,
    })
    return { path }
  } catch (err) {
    void logLine('WARN', `更新下载失败：${String(err)}`)
    return { error: String(err) }
  }
}

export function cancelUpdate(): void {
  void call('update_cancel')
}

/** 已经下好、等着重启安装的那份（路径 + 版本号），没有返回 null */
export async function updateReady(): Promise<UpdateReady | null> {
  return await call<UpdateReady | null>('update_ready')
}

/** 丢掉已下载的安装包（版本对不上、文件被删时用） */
export function discardUpdate(): void {
  void call('update_discard')
}

/** 设置页已经画出来了 —— 让 Rust 收起更新时的等待小窗 */
/** 新年彩蛋状态：是否在跨年窗口内、祝福年份、副标题（空串 = 不显示） */
export interface SeasonStatus {
  active: boolean
  year: number
  subtitle: string
}

export async function seasonStatus(): Promise<SeasonStatus | null> {
  return await call<SeasonStatus>('season_status')
}

export function splashDone(): void {
  void call('splash_done')
}

/** 启动更新程序并退出当前进程；失败返回错误文案 */
export async function applyUpdate(): Promise<{ error?: string }> {
  try {
    if (!isTauri) return { error: '浏览器预览里不能更新' }
    const mod = await import('@tauri-apps/api/core')
    await mod.invoke('update_apply')
    return {}
  } catch (err) {
    void logLine('WARN', `应用更新失败：${String(err)}`)
    return { error: String(err) }
  }
}
