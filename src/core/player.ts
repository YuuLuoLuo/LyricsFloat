/**
 * 播放薄状态：只负责时钟校准与把后端歌词快照映射到 runtime。
 *
 * 取词 / 解析 / 当前句 / 封面取色 / 任务栏文案都在 Rust 歌词引擎里；
 * 本文件保留：
 * - `player-tick` 的时钟校准（rAF 平滑渲染用）
 * - `lyric-state` 订阅与 hydration
 * - 浏览器预览的演示歌词（非 Tauri 环境）
 */

import { clock } from './clock'
import { runtime, settings, isTauriEnv, vizData } from './store'
import {
  getNowPlaying,
  listenLyricState,
  listenNative,
  lyricEngineConfigure,
  lyricStateGet,
  currentLabel,
  logLine,
} from './bridge'
import type { LyricState } from './bridge'
import { buildDemoLyric, DEMO_TRACK } from './demo'

interface NowPlaying {
  app?: string
  title: string
  artist: string
  album: string
  duration: number
  position: number
  raw_position?: number
  age?: number
  playing: boolean
  seeked?: boolean
  fresh?: boolean
  stale?: boolean
  estimated?: boolean
  kind?: string
  ncm_active?: boolean
}

/** 当前取词配置快照（已启用、按优先级排列的词源 + 手动匹配表） */
export function engineConfigSnapshot() {
  return {
    sources: settings.lyric.sources
      .filter((s) => s.enabled)
      .map((s) => ({
        id: s.id,
        kind: s.kind,
        path: s.path ?? '',
        name: s.name,
        ...(s.custom ? { custom: s.custom } : {}),
      })),
    offsetMs: settings.lyric.offsetMs,
    titleClean: settings.lyric.titleClean,
    picks: settings.lyric.picks,
    matches: settings.lyric.matches,
  }
}

/** 把取词配置整体推给后端歌词引擎（设置变更时调用） */
export function pushEngineConfig(): void {
  if (!isTauriEnv()) return
  void lyricEngineConfigure(engineConfigSnapshot())
}

/** 时间偏移变化：后端重建当前文档，不需要重新联网取词 */
export function reapplyOffset(): void {
  pushEngineConfig()
}

/** 把后端歌词快照写进 runtime（词板与设置页预览共用） */
function applyLyricState(s: LyricState): void {
  const t = s.track || ({} as LyricState['track'])
  runtime.trackTitle = t.title || ''
  runtime.trackArtist = t.artist || ''
  runtime.trackAlbum = t.album || ''
  runtime.trackApp = t.app || ''
  if (t.duration) runtime.duration = t.duration
  runtime.doc = s.doc ?? null
  runtime.loading = !!s.loading
  runtime.notice = s.notice || ''
  runtime.source = s.source || ''
  runtime.sourceId = s.source_id || ''
  runtime.ncmActive = !!s.ncm_active
  runtime.trackCover = s.cover?.data_url || ''
  runtime.coverColor = s.cover?.color || ''
  runtime.playing = !!s.playing
  runtime.searching = !!s.fetching
}

let lastRawMs = Number.NaN
let lastAdvanceAt = 0
let lastTickAt = 0
let negStreak = 0
let backStreak = 0
let backPos: { pos: number; at: number } | null = null
let moveStreak = 0
let prevPlaying = false
let lastTickKey = ''

const LOG_BUILD = true
let diagAt = 0
let roleTag = ''

function diagSync(posMs: number, rawMs: number, playing: boolean, np: NowPlaying): void {
  const now = performance.now()
  const shown = clock.read()
  const diff = shown - posMs
  const gap = diagAt ? Math.round(now - diagAt) : 999_999
  const force = Math.abs(diff) > 250 && gap >= 1000
  if (!force && gap < 8000) return
  diagAt = now
  void logLine(
    'INFO',
    `同步 估算=${Math.round(posMs)}ms 时钟=${Math.round(shown)}ms 差=${Math.round(diff)}ms` +
      ` raw=${Math.round(rawMs)}ms kind=${np.kind ?? '?'} stale=${np.stale ? 1 : 0}` +
      ` est=${np.estimated ? 1 : 0} gap=${gap}ms w=${roleTag} play=${playing ? 1 : 0}` +
      ` seek=${np.seeked ? 1 : 0} fresh=${np.fresh ? 1 : 0} age=${(np.age ?? 0).toFixed(2)}s`,
  )
}

let assumed: { playing: boolean; until: number } | null = null
const ASSUME_MS = 4000

export function assumePlaying(on: boolean): void {
  assumed = { playing: on, until: performance.now() + ASSUME_MS }
}

export function reportedPlaying(): boolean {
  return lastReportedPlaying
}
let lastReportedPlaying = false
let pausedBase = Number.NaN
let seekHoldUntil = 0
const SEEK_HOLD_MS = 2500

export function markUserSeek(posMs: number): void {
  clock.seek(posMs)
  seekHoldUntil = performance.now() + SEEK_HOLD_MS
  lastRawMs = Number.NaN
  negStreak = 0
  pausedBase = Number.NaN
  backStreak = 0
  backPos = null
}

export function clearSeekHold(): void {
  seekHoldUntil = 0
}

function calibrate(posMs: number, np: NowPlaying): void {
  if (performance.now() < seekHoldUntil) return
  const now = performance.now()
  const kind = np.kind ?? ''
  const fresh = !!np.fresh
  const stale = !!np.stale || kind === 'coasting'
  const diff = posMs - clock.read()

  if (kind === 'frozen') {
    clock.halt()
    if (Math.abs(clock.read() - posMs) > 30) clock.seek(posMs)
    backStreak = 0
    backPos = null
    return
  }
  if (diff >= 0) {
    negStreak = 0
    backStreak = 0
    backPos = null
    clock.sync(posMs)
    return
  }
  if (diff > -500) {
    backStreak = 0
    backPos = null
    return
  }
  negStreak++
  if (stale || !fresh) {
    backStreak = 0
    backPos = null
    return
  }
  const consistent =
    backPos !== null && Math.abs(posMs - backPos.pos) <= now - backPos.at + 700
  backStreak = consistent ? backStreak + 1 : 1
  backPos = { pos: posMs, at: now }
  if (backStreak >= 2) {
    clock.seek(posMs)
    backStreak = 0
    backPos = null
    negStreak = 0
  }
}

function applyTick(np: NowPlaying, newTrack = false): void {
  const now = performance.now()
  lastTickAt = now
  const rawSec = typeof np.raw_position === 'number' ? np.raw_position : np.position
  const rawMs = Math.max(0, rawSec * 1000)
  const posMs = Math.max(0, np.position * 1000)

  const changed = rawMs !== lastRawMs
  if (changed) {
    const firstSeen = Number.isNaN(lastRawMs)
    lastRawMs = rawMs
    lastAdvanceAt = now
    if (!firstSeen && !np.playing) moveStreak++
  }
  if (np.playing) moveStreak = 0

  const misreport = !np.playing && moveStreak >= 2 && now - lastAdvanceAt < 2000
  lastReportedPlaying = np.playing
  let playing = np.playing || misreport

  if (assumed) {
    if (np.ncm_active || now >= assumed.until || np.playing === assumed.playing) {
      assumed = null
    } else {
      playing = assumed.playing
    }
  }

  if (playing && !prevPlaying) {
    lastRawMs = rawMs
    lastAdvanceAt = now
    pausedBase = Number.NaN
    negStreak = 0
    backStreak = 0
    backPos = null
    if (LOG_BUILD) void logLine('INFO', `恢复播放：基准重置 @ ${Math.round(posMs)}ms`)
  }
  prevPlaying = playing

  const kind = np.kind ?? ''
  const frozen = playing && kind === 'frozen'
  clock.setPlaying(playing && !frozen)

  if (newTrack) {
    clock.seek(posMs)
    seekHoldUntil = 0
    negStreak = 0
    backStreak = 0
    backPos = null
    pausedBase = Number.NaN
  } else if (np.seeked) {
    clock.seek(posMs)
    seekHoldUntil = Math.max(seekHoldUntil, performance.now() + 600)
    negStreak = 0
    backStreak = 0
    backPos = null
    pausedBase = Number.NaN
  } else if (playing) {
    pausedBase = Number.NaN
    calibrate(posMs, np)
  } else {
    const repeated = !Number.isNaN(pausedBase) && Math.abs(posMs - pausedBase) <= 50
    const moved = !Number.isNaN(pausedBase) && !repeated
    pausedBase = posMs
    if (performance.now() >= seekHoldUntil) clock.syncPaused(posMs, moved)
    negStreak = 0
  }

  if (LOG_BUILD) diagSync(posMs, rawMs, playing, np)

  runtime.playing = playing
  runtime.position = np.position
  runtime.rawPosition = rawSec
  runtime.duration = np.duration
  runtime.ncmActive = !!np.ncm_active
  if (np.title) {
    runtime.trackTitle = np.title
    runtime.trackArtist = np.artist
    runtime.trackAlbum = np.album
    runtime.trackApp = np.app ?? ''
  }
}

function handleTick(np: NowPlaying): void {
  const key = `${np.title}\u0001${np.artist}`
  const newTrack = key !== lastTickKey
  if (newTrack) {
    lastTickKey = key
    runtime.loading = true
  }
  applyTick(np, newTrack)
}

/** 演示模式：非 Tauri 环境（浏览器预览 / 调试）下自转 */
function startDemo(): void {
  runtime.doc = buildDemoLyric()
  runtime.trackTitle = DEMO_TRACK.title
  runtime.trackArtist = DEMO_TRACK.artist
  runtime.source = '演示'
  runtime.playing = true
  clock.reset(0)
  clock.setPlaying(true)
  startDemoViz()
}

let demoVizTimer: ReturnType<typeof setInterval> | null = null

function startDemoViz(): void {
  if (demoVizTimer) return
  demoVizTimer = setInterval(() => {
    const t = performance.now() / 1000
    const n = Math.max(16, Math.min(96, settings.viz.waveBands))
    const b = Array.from({ length: n }, (_, i) => {
      const tilt = 1 - i / n
      const wave = 0.45 + 0.45 * Math.sin(t * 2.1 + i * 0.42)
      const beat = 0.55 + 0.45 * Math.sin(t * 6.2)
      return Math.round(Math.max(0.04, Math.min(1, tilt * wave * beat + 0.08)) * 255)
    })
    const lv = Math.max(0.15, Math.min(1, 0.45 + 0.4 * Math.sin(t * 3.1)))
    vizData.frame = { b, lv: Math.round(lv * 255) }
    vizData.level = lv
  }, 33)
}

export async function initPlayer(): Promise<() => void> {
  if (!isTauriEnv()) {
    startDemo()
    return () => {}
  }

  roleTag = (await currentLabel()) || ''
  await lyricEngineConfigure(engineConfigSnapshot())
  const offState = await listenLyricState(applyLyricState)
  const off = await listenNative({
    onTrackChanged: (p) => handleTick(p as NowPlaying),
    onTick: (p) => handleTick(p as NowPlaying),
    onStopped: () => {
      lastTickKey = ''
      lastRawMs = Number.NaN
      lastAdvanceAt = 0
      negStreak = 0
      backStreak = 0
      backPos = null
      moveStreak = 0
      pausedBase = Number.NaN
      prevPlaying = false
      assumed = null
      clock.setPlaying(false)
      runtime.doc = null
      runtime.playing = false
      runtime.trackTitle = ''
      runtime.trackArtist = ''
      runtime.trackAlbum = ''
      runtime.trackApp = ''
      runtime.trackCover = ''
      runtime.coverColor = ''
      runtime.source = ''
      runtime.sourceId = ''
      runtime.ncmActive = false
      runtime.notice = '暂无播放中的媒体'
    },
  })

  // 先恢复当前曲目时钟，再同步一次后端歌词快照（避免错过事件）
  const np = await getNowPlaying()
  if (np) handleTick(np as NowPlaying)
  const st = await lyricStateGet()
  if (st) applyLyricState(st)

  return () => {
    off()
    offState()
  }
}

let pumping = false
let lastPumpAt = 0
let pumpWarnAt = 0

export async function pumpIfStale(): Promise<void> {
  if (!isTauriEnv() || pumping) return
  const t = performance.now()
  if (t - lastTickAt < 2000) return
  if (t - lastPumpAt < 600) return
  lastPumpAt = t
  pumping = true
  try {
    if (t - lastTickAt > 12000 && t - pumpWarnAt > 60000) {
      pumpWarnAt = t
      void logLine(
        'WARN',
        `播放事件断了 ${Math.round((t - lastTickAt) / 1000)} 秒，改用快照轮询补上`,
      )
    }
    const np = await getNowPlaying()
    if (np) handleTick(np as NowPlaying)
  } catch {
    /* 后端这一拍没给出来，等下一拍 */
  } finally {
    pumping = false
  }
}
