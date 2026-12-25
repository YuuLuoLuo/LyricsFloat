/**
 * 播放状态与歌词调度。
 *
 * 播放状态来自系统 SMTC（Rust 侧轮询后 emit），歌词按「曲名+歌手+时长」
 * 到网易云 / lrclib 拉一次，之后进本地缓存。这里只做三件事：
 * 1. 收到 tick 就校准时钟
 * 2. 换歌就换歌词
 * 3. 找不到歌词时把原因写进 notice，别让词板空着不说话
 */

import { clock } from './clock'
import { runtime, settings, isTauriEnv, pickOf, matchOf, trackKey, vizData } from './store'
import {
  fetchLyric,
  getNowPlaying,
  listenNative,
  getCover,
  logLine,
  currentLabel,
  ncmLyricInfo,
  ncmReportLyric,
} from './bridge'
import type { LyricSourceSpec, Query } from './bridge'
import { parseLyric, mergeTranslation, synthesizeWords } from './parser'
import { buildDemoLyric, DEMO_TRACK } from './demo'
import type { LyricDoc } from './types'

interface NowPlaying {
  app?: string
  title: string
  artist: string
  album: string
  duration: number
  /** 采样时刻的软件估算位置（秒），校准只认它 */
  position: number
  /** 播放器 SMTC 原始 Position（秒），仅诊断 */
  raw_position?: number
  /** timeline 多久没刷新（秒） */
  age?: number
  playing: boolean
  /** 这一拍检测到可信的进度拖动（Rust 侧判定） */
  seeked?: boolean
  /** 这条 timeline 是不是刚刷新过（age ≤ 2.5s） */
  fresh?: boolean
  /** 数据已过期（滑行/冻结），不可拿来反向回锚 */
  stale?: boolean
  /** position 是否含估算 */
  estimated?: boolean
  /** reported | extrapolated | coasting | frozen */
  kind?: string
  /** 网易云增强是否接管了这一拍 */
  ncm_active?: boolean
}

let raw: { lrc: string; trans: string; yrc: string } | null = null
let loadToken = 0
let currentKey = ''
/** 上一次取词用的词源（空串 = 自动）。用户手动切源时靠它触发重取 */
let loadedPrefer = ''
/** 上一次取词用的「用户手动挑的候选」，切源/换曲/重点候选都靠它触发重取 */
let loadedPick = ''
/** 上一次取词用的「手动匹配关键词」（空串 = 自动匹配），改了它也要重取 */
let loadedQuery = ''
/** 失败重试：下次允许重新取词的时刻（epoch ms），0 = 不重试 */
let retryAt = 0
/** 连续失败次数（决定退避时长） */
let failCount = 0
/** 本窗口是否有一次取词正在路上（避免同一请求每拍重发） */
let fetching = false

/** 失败退避：2s → 4s → 8s → 16s → 30s 封顶（断网恢复后最多 30 秒内自动重搜） */
function nextRetryDelay(): number {
  return Math.min(30_000, 2000 * 2 ** Math.min(Math.max(failCount - 1, 0), 4))
}

/**
 * 当前启用的词源（按优先级）。
 *
 * 只把 `enabled` 的传下去：排序留在这里，Rust 那边只管"按这个顺序搜、按这个顺序打平"。
 */
function enabledSources(): LyricSourceSpec[] {
  return settings.lyric.sources
    .filter((s) => s.enabled)
    .map((s) => ({
      id: s.id,
      kind: s.kind,
      path: s.path ?? '',
      name: s.name,
      ...(s.custom ? { custom: s.custom } : {}),
    }))
}

/** 词源组合的签名：顺序、启停、本地路径变了都要重取同一首歌 */
function sourceSig(): string {
  return enabledSources()
    .map((s) => `${s.id}#${s.path}${s.custom ? '#' + JSON.stringify(s.custom) : ''}`)
    .join(';')
}

/**
 * 搜索锁。
 *
 * 切源后到结果回来这段时间里把设置页的词源按钮锁住 —— 连点时几个请求同时跑，
 * 谁先回来谁覆盖，用户会看到"切过去那次根本没搜"。超时兜底放在 15 秒：
 * 网络卡住时不能让按钮一直点不动。
 */
const SEARCH_TIMEOUT_MS = 15_000
let searchTimer: ReturnType<typeof setTimeout> | null = null

function beginSearch(): void {
  runtime.searching = true
  if (searchTimer) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    searchTimer = null
    runtime.searching = false
  }, SEARCH_TIMEOUT_MS)
}

function endSearch(): void {
  if (searchTimer) {
    clearTimeout(searchTimer)
    searchTimer = null
  }
  runtime.searching = false
}

function buildDoc(): LyricDoc | null {
  if (!raw) return null
  const useYrc = raw.yrc.trim().length > 0
  const primary = useYrc ? raw.yrc : raw.lrc
  if (!primary.trim()) return null

  let doc = parseLyric(primary)
  // 逐字稿太少说明只是片段，退回普通 LRC
  if (useYrc && raw.lrc.trim()) {
    const plain = parseLyric(raw.lrc)
    if (doc.lines.length < plain.lines.length * 0.8) doc = plain
  }
  if (raw.trans.trim()) doc = mergeTranslation(doc, raw.trans)
  // 没有官方逐字时间轴的行，用行时长均分兜底（外观页的逐字开关自己决定要不要用）
  doc = synthesizeWords(doc)

  // 网易云增强接管期间禁用时间偏移（进度完全用插件上报）
  const off = runtime.ncmActive ? 0 : settings.lyric.offsetMs
  if (off) {
    doc = {
      ...doc,
      lines: doc.lines.map((l) => ({
        ...l,
        start: Math.max(0, l.start + off),
        end: Math.max(0, l.end + off),
        words: l.words?.map((w) => ({
          ...w,
          start: Math.max(0, w.start + off),
          end: Math.max(0, w.end + off),
        })),
      })),
    }
  }
  return doc
}

export function reapplyOffset(): void {
  if (!raw) return
  runtime.doc = buildDoc()
}

/**
 * 当前这首该用哪组关键词、哪条候选。
 *
 * 手动匹配优先：记录里的关键词 + 记录里那条候选；没有记录才轮到自动匹配
 * （自动关键词 + `picks` 里手动挑的那条）。取词和每拍比对共用这一处，
 * 免得两边逻辑走岔 —— 走岔的症状就是"点了没反应"或"每拍都在重取"。
 */
function activeChoice(np: NowPlaying): { pick: string; query: Query | null; qsig: string } {
  const m = matchOf(np.title, np.artist)
  if (m) {
    const query = { title: m.title, artist: m.artist }
    return { pick: m.pick, query, qsig: `${m.title}\u0001${m.artist}` }
  }
  return { pick: pickOf(np.title, np.artist), query: null, qsig: '' }
}

async function loadLyric(np: NowPlaying): Promise<void> {
  const key = trackKey(np.title, np.artist)
  const sameTrack = key === currentKey
  // 手选/手动匹配都是"按曲目记"的：换歌不用清，这首歌自己的记录会跟着回来
  // 标题清洗开关也参与"同一请求"判定：切换后同一首歌要重搜一次
  const prefer = `${sourceSig()}|clean=${settings.lyric.titleClean ? 1 : 0}|ncm=${runtime.ncmActive ? 1 : 0}`
  const { pick, query, qsig } = activeChoice(np)
  // 词源顺序/启停变了、改了候选、或换了匹配关键词，同一首歌也要重新取一次
  const sameReq = sameTrack && prefer === loadedPrefer && pick === loadedPick && qsig === loadedQuery
  const retryDue = retryAt > 0 && Date.now() >= retryAt
  // 同一请求正在路上就别重复发；失败后未到重试时间也先等着
  if (sameReq && fetching) return
  if (sameReq && !retryDue) return
  // 换了请求（换歌/换源/换候选/改关键词）：重试计数归零
  if (!sameReq) {
    failCount = 0
    retryAt = 0
  }
  /**
   * 只是换了词源：不重置封面、不置 loading。
   *
   * 换歌时那套"清空 + loading"是为了别让上一首的封面/歌词残留；
   * 但同一首歌换源时，旧歌词和封面都还是这首的，清掉反而让词板先空一下
   * 再填回来 —— 用户看到的就是"切个词源屏幕闪了一下"。
   */
  const soft = sameTrack
  currentKey = key
  loadedPrefer = prefer
  loadedPick = pick
  loadedQuery = qsig
  // 换歌后必须丢掉上一首的进度基准，否则新歌起始进度恰好和旧值一样时
  // 会被当成"没变化"，时钟就留在上一首的位置
  lastRawMs = Number.NaN
  negStreak = 0
  moveStreak = 0
  pausedBase = Number.NaN
  backStreak = 0
  backPos = null
  // 换歌时上一条命令的乐观值作废，交给新歌自己的采样
  assumed = null
  const token = ++loadToken
  fetching = true

  runtime.trackTitle = np.title
  runtime.trackArtist = np.artist
  runtime.trackAlbum = np.album
  runtime.trackApp = np.app ?? ''
  if (!soft) {
    runtime.trackCover = ''
    runtime.coverColor = ''
    runtime.notice = ''
    runtime.loading = true
    lastCoverTry = performance.now()
    void loadCover(token)
  }

  try {
    beginSearch()
    // 网易云增强接管：优先用插件给的网易云原生歌词；纯音乐不回落，原生失败只回落网易云在线源
    if (runtime.ncmActive) {
      const info = await ncmLyricInfo()
      if (token !== loadToken) return
      if (info && info.active) {
        if (info.status === 'ready' && (info.lrc.trim() || info.yrc.trim())) {
          raw = { lrc: info.lrc, trans: info.trans, yrc: info.yrc }
          runtime.doc = buildDoc()
          runtime.source = '网易云增强'
          runtime.sourceId = 'ncm'
          runtime.notice = runtime.doc ? '' : '歌词内容为空'
          failCount = 0
          retryAt = 0
          void ncmReportLyric(info.song_id, 'native')
          void logLine(
            'INFO',
            `歌词已装载：${np.title}（网易云增强，${runtime.doc?.lines.length ?? 0} 行）`,
          )
          return
        }
        if (info.status === 'pure' || info.pure_music) {
          raw = null
          runtime.doc = null
          runtime.source = '网易云增强'
          runtime.sourceId = 'ncm'
          runtime.notice = '纯音乐，无歌词'
          failCount = 0
          retryAt = 0
          void ncmReportLyric(info.song_id, 'pure')
          return
        }
        if (info.status === 'loading') {
          runtime.notice = '正在获取原生歌词'
          void ncmReportLyric(info.song_id, 'fetching')
          failCount = 0
          retryAt = Date.now() + 700
          return
        }
        if (info.status === 'fail') {
          // 只回落现有「网易云」在线词源，其它词源接管期间不参与
          const only: LyricSourceSpec[] = [
            { id: 'netease', kind: 'builtin', path: '', name: '网易云' },
          ]
          const fb = await fetchLyric(np.title, np.artist, np.duration, only, '', null)
          if (token !== loadToken) return
          if (fb) {
            raw = { lrc: fb.lrc, trans: fb.trans, yrc: fb.yrc }
            runtime.doc = buildDoc()
            runtime.source = '网易云在线源（回落）'
            runtime.sourceId = fb.source_id || 'netease'
            runtime.notice = runtime.doc ? '' : '歌词内容为空'
            failCount = 0
            retryAt = 0
            void ncmReportLyric(info.song_id, 'fallback_ok')
            void logLine(
              'INFO',
              `歌词已装载：${np.title}（原生失败，已回落网易云在线源，${runtime.doc?.lines.length ?? 0} 行）`,
            )
            return
          }
          raw = null
          runtime.doc = null
          runtime.source = ''
          runtime.sourceId = ''
          runtime.notice = `没有找到《${np.title}》的歌词`
          failCount++
          const delay = nextRetryDelay()
          retryAt = Date.now() + delay
          void ncmReportLyric(info.song_id, 'fallback_fail')
          return
        }
      }
    }
    const payload = await fetchLyric(
      np.title,
      np.artist,
      np.duration,
      enabledSources(),
      pick,
      query,
    )
    if (token !== loadToken) {
      // 结果回来时已有更新的一次请求（或已停止播放）：丢弃是正常并发，但留一行便于排查
      void logLine(
        'WARN',
        `歌词结果已到达但请求已被更新，丢弃：${np.title} - ${np.artist}（${payload ? payload.source : '空'}）`,
      )
      return
    }

    if (!payload) {
      // 同一首歌换源失败时不要把已经在放的歌词清掉 ——
      // 快速来回切词源，只要有一个源没结果就整块空白，比"暂时沿用旧歌词"糟得多。
      if (!soft) {
        raw = null
        runtime.doc = null
        runtime.source = ''
        runtime.sourceId = ''
      }
      // 一个源都没开时说清楚是"没开"，别让人以为歌没歌词
      const specs = enabledSources()
      runtime.notice = specs.length
        ? `没有找到《${np.title}》的歌词`
        : '所有歌词源都已停用'
      // 失败不能当"已经取过"：安排退避重试，联网恢复后自动重搜
      failCount++
      const delay = nextRetryDelay()
      retryAt = Date.now() + delay
      void logLine(
        'WARN',
        `歌词为空：${np.title} - ${np.artist}（词源：${specs.map((s) => s.id).join(' → ') || '无'}，${Math.round(delay / 1000)} 秒后重试）`,
      )
      return
    }

    raw = { lrc: payload.lrc, trans: payload.trans, yrc: payload.yrc }
    runtime.doc = buildDoc()
    runtime.source = payload.source
    runtime.sourceId = payload.source_id || ''
    runtime.notice = runtime.doc ? '' : '歌词内容为空'
    failCount = 0
    retryAt = 0
    void logLine(
      'INFO',
      `歌词已装载：${np.title}（${payload.source}，${runtime.doc?.lines.length ?? 0} 行）`,
    )
  } catch (err) {
    // 请求异常 / 歌词解析异常：不吞掉，记下来并按退避重试
    if (token === loadToken) {
      failCount++
      const delay = nextRetryDelay()
      retryAt = Date.now() + delay
      void logLine(
        'WARN',
        `歌词装载异常：${np.title} - ${np.artist} → ${String(err)}（${Math.round(delay / 1000)} 秒后重试）`,
      )
    }
  } finally {
    // 只有"最新那次"才能解锁：旧的请求结束不该把新搜索的锁打开
    if (token === loadToken) {
      fetching = false
      runtime.loading = false
      endSearch()
    }
  }
}

/**
 * 封面取不到时用的背景色（中灰）
 */
const NO_COVER_COLOR = '#808080'

/**
 * 从封面取一个适合做背景的主色。
 *
 * 缩到 24×24 再逐像素统计。跳过太暗、太亮和几乎无彩色的像素 ——
 * 封面常有黑边和白底，直接取平均会得到一片深灰/浅灰，看着像"取色没生效"。
 * 剩下的按饱和度加权平均；一个合格像素都没有（纯黑白封面）就退到中灰。
 */
function dominantColor(src: string): Promise<string> {
  return new Promise((resolve) => {
    const img = new Image()
    img.onload = () => {
      try {
        const n = 24
        const canvas = document.createElement('canvas')
        canvas.width = n
        canvas.height = n
        const ctx = canvas.getContext('2d')
        if (!ctx) return resolve(NO_COVER_COLOR)
        ctx.drawImage(img, 0, 0, n, n)
        const { data } = ctx.getImageData(0, 0, n, n)

        let r = 0
        let g = 0
        let b = 0
        let w = 0
        for (let i = 0; i < data.length; i += 4) {
          const R = data[i]
          const G = data[i + 1]
          const B = data[i + 2]
          const max = Math.max(R, G, B)
          const min = Math.min(R, G, B)
          const sat = max === 0 ? 0 : (max - min) / max
          const lum = (R * 299 + G * 587 + B * 114) / 1000
          if (lum < 24 || lum > 236 || sat < 0.12) continue
          // 饱和度高的权重更大；太亮太暗的再压一压
          const weight = sat * (1 - Math.abs(lum - 128) / 160)
          r += R * weight
          g += G * weight
          b += B * weight
          w += weight
        }
        if (w < 0.001) return resolve(NO_COVER_COLOR)
        const hex = (v: number) =>
          Math.max(0, Math.min(255, Math.round(v / w)))
            .toString(16)
            .padStart(2, '0')
        resolve(`#${hex(r)}${hex(g)}${hex(b)}`)
      } catch {
        resolve(NO_COVER_COLOR)
      }
    }
    img.onerror = () => resolve(NO_COVER_COLOR)
    img.src = src
  })
}

/**
 * 封面是 Rust 换歌时才去读一次流的，前端问到的时机可能比缓存早一点，
 * 所以取不到就隔一小会儿重试几次，别一直空着。
 */
async function loadCover(token: number): Promise<void> {
  for (let i = 0; i < 10; i++) {
    const url = await getCover()
    if (token !== loadToken) return
    if (url) {
      runtime.trackCover = url
      // 主色总是算一份：用户随时可能打开「从封面取色」，
      // 那时不该再等一次换歌。24×24 的采样，开销可以忽略。
      const color = await dominantColor(url)
      if (token === loadToken) runtime.coverColor = color
      return
    }
    await new Promise((r) => setTimeout(r, 700))
  }
}

let lastRawMs = Number.NaN
let lastAdvanceAt = 0
let lastCoverTry = 0
/**
 * 最近一次真正收到 tick 的时刻（performance.now）。
 *
 * 任务栏歌词窗口是独立 webview，事件偶发会断（窗口被重排、IPC 卡住之类），
 * 断了以后时钟只会一路外推：同一句歌词一直挂着、切歌也不换。用这个时间戳
 * 判定"多久没吃上饭了"，超时就自己拉一次快照（见 pumpIfStale）。
 */
let lastTickAt = 0
/** 连续几次采样都说"我们比播放器超前"（诊断保留） */
let negStreak = 0
/** 连续几拍"新鲜且一致"的倒退采样（真实向后拖动才回锚） */
let backStreak = 0
let backPos: { pos: number; at: number } | null = null
/** 播放器报 Paused、进度却还在往前走的次数（见 applyTick 里的误报判断） */
let moveStreak = 0

/** 上一拍认定的"在不在播"，用来捕捉「暂停 → 播放」这一拍（要重置外推基准） */
let prevPlaying = false

/**
 * 与 Rust 侧 `about::LOG_BUILD` 对应：只有诊断日志版才把这些细节写进日志。
 * 正式版留 false（或直接删掉这个开关，把下面的调用一起删）。
 */
const LOG_BUILD = true

/**
 * 同步诊断：把"播放器报的位置"和"我们算出来的时钟"并排记下来。
 *
 * 最关键的数是 `外推` —— 后端已经把 `Position` 按 LastUpdatedTime 补到"现在"了，
 * 前端又按"距上次 raw 变化多久"再加一次。两层叠加一旦遇到迟到的一拍，
 * 多算的就是整整一拍；快歌里这就是"突然抢半句、下一拍又退回来"。
 * 所以每 8 秒留一行基线，偏差超过 250ms 立刻单独记一行。
 */
let diagAt = 0
/** 当前窗口（board / settings）：两个窗口各有播放循环，日志里得能分清是谁打的 */
let roleTag = ''

function diagSync(posMs: number, rawMs: number, playing: boolean, np: NowPlaying): void {
  const now = performance.now()
  const shown = clock.read()
  const diff = shown - posMs
  // 首次调用 diagAt=0：不能算成“距上次 0ms”否则永远早退不记录（旧 bug）
  const gap = diagAt ? Math.round(now - diagAt) : 999_999
  // 偏差大时立刻记，但最多每秒一行：持续偏着的时候不该把日志刷爆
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

/**
 * 媒体命令成功后的乐观状态（到期时间戳）。
 *
 * 命令返回 true 只代表播放器接受了，不代表它已经刷新 SMTC 状态 —— 网易云实测
 * 能拖到 10 秒。这期间按命令结果先画（图标、时钟、词板显隐都跟着走），
 * 到期或真实状态追上了就自动交还。只在用户手点按钮后设置，不参与自动推断。
 */
let assumed: { playing: boolean; until: number } | null = null
/** 乐观窗口：够覆盖滞后最狠的那批播放器，又不至于让"其实没播"一直骗着自己 */
const ASSUME_MS = 4000

/** 媒体命令成功后由按钮调用：先按"已经切过去了"显示，等真值追上 */
export function assumePlaying(on: boolean): void {
  assumed = { playing: on, until: performance.now() + ASSUME_MS }
}

/**
 * 播放器**自己上报**的在播状态（不含误报判定与命令乐观值）。
 *
 * 按钮用它判断"命令发出去这么久，播放器还是不认账" —— 这时补发一次显式的
 * play/pause（幂等），对付那种缓存状态卡住、把命令吞掉的播放器。
 */
export function reportedPlaying(): boolean {
  return lastReportedPlaying
}
let lastReportedPlaying = false
/** 暂停期间上一次报上来的位置，用来分辨"重复采样"和"用户拖了进度条" */
let pausedBase = Number.NaN
/**
 * 用户刚拖过进度条的保护窗口（时间戳）。
 *
 * seek 之后播放器不一定马上刷新 timeline，Rust 那边报上来的可能还是旧位置。
 * 这段时间内一律不拿采样去校准时钟 —— 否则刚拖到 2:30，下一拍就被"-500ms 以上
 * 算超前"的逻辑拽回 1:10，看起来就是"拖了没用、歌词原地不动"。
 */
let seekHoldUntil = 0
/** 保护窗口时长：够等播放器把 timeline 刷一次（实测 1~5 秒，这里取 2.5 秒） */
const SEEK_HOLD_MS = 2500

/**
 * 拖完进度条：先把时钟直接对齐到目标位置，并开保护窗口。
 *
 * 调用方只负责传目标毫秒数，位置读数（`runtime.position`）由后端采样回填，
 * 不要在这里伪造。
 */
export function markUserSeek(posMs: number): void {
  clock.seek(posMs)
  seekHoldUntil = performance.now() + SEEK_HOLD_MS
  // 辅助状态一起清：否则"上一拍 raw"会把 seek 后的采样判成 timeline 滞后
  lastRawMs = Number.NaN
  negStreak = 0
  pausedBase = Number.NaN
  backStreak = 0
  backPos = null
}

/** seek 被播放器拒绝时立刻结束保护窗口，让真实位置把时钟拉回去 */
export function clearSeekHold(): void {
  seekHoldUntil = 0
}

/**
 * 用后端估算位置校准时钟。
 *
 * 规则：
 * - 新鲜数据（fresh）且我们落后：超 400ms 直接对齐，120~400ms 走 drift；
 * - 滑行（coasting / stale / 非新鲜 reported）：只允许正向收敛，**绝不反向拽**；
 * - 冻结（kind=frozen）：时钟停在冻结位置，不自己往前走；
 * - 真实向后拖动：优先由 `np.seeked`、曲目切换、用户拖动处理；新鲜数据上确实
 *   出现大幅倒退时，要求**连续 2 拍新鲜且位置彼此连续**才回锚，单拍 blip 忽略。
 */
function calibrate(posMs: number, np: NowPlaying): void {
  if (performance.now() < seekHoldUntil) return

  const now = performance.now()
  const kind = np.kind ?? ''
  const fresh = !!np.fresh
  const stale = !!np.stale || kind === 'coasting'
  const diff = posMs - clock.read()

  // 冻结：后端判定数据长时间没更新（缓冲/断网），时钟停在估算位置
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
    // 正向：超阈值直接跳、120~400 走 drift、小于噪声忽略（clock.sync 内部处理）
    clock.sync(posMs)
    return
  }

  // 我们超前
  if (diff > -500) {
    backStreak = 0
    backPos = null
    return
  }
  negStreak++
  // 过期/滑行数据：不拿来反向回锚
  if (stale || !fresh) {
    backStreak = 0
    backPos = null
    return
  }
  // 新鲜的大幅倒退：连续 2 拍且位置彼此连续才认定为真实向后拖动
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
  // SMTC 的 Position 单位是**秒**，歌词时间轴和时钟一律用**毫秒**。
  const rawSec = typeof np.raw_position === 'number' ? np.raw_position : np.position
  const rawMs = Math.max(0, rawSec * 1000)
  // 后端给的已经是采样时刻的估算位置（含外推/滑行/冻结），前端不再二次外推
  const posMs = Math.max(0, np.position * 1000)

  // 只追踪播放器原始位置的变化：用来判断"播放器报 Paused、raw 却一直在前进"的误报，
  // 以及"从头到尾没刷新过"的恢复。不能再拿估算位置判断（滑行时它每拍都变）。
  const changed = rawMs !== lastRawMs
  if (changed) {
    const firstSeen = Number.isNaN(lastRawMs)
    lastRawMs = rawMs
    lastAdvanceAt = now
    if (!firstSeen && !np.playing) moveStreak++
  }
  if (np.playing) moveStreak = 0

  // 播放器报 Paused、进度却还在往前走的误报：连续两次前进才重新认定在播
  const misreport = !np.playing && moveStreak >= 2 && now - lastAdvanceAt < 2000
  lastReportedPlaying = np.playing
  let playing = np.playing || misreport

  // 媒体命令刚发成功：先按命令结果走，别干等播放器回报。
  // 网易云增强接管时插件状态约 180ms 就回报，不能再用乐观值盖住真实状态，
  // 否则在网易云里点暂停后软件还会继续按"播放中"跑几秒
  if (assumed) {
    if (np.ncm_active || now >= assumed.until || np.playing === assumed.playing) {
      assumed = null
    } else {
      playing = assumed.playing
    }
  }

  // 从暂停恢复：清掉暂停期间的判定状态（后端状态机自己处理时间连续性）
  if (playing && !prevPlaying) {
    lastRawMs = rawMs
    lastAdvanceAt = now
    pausedBase = Number.NaN
    negStreak = 0
    backStreak = 0
    backPos = null
    if (LOG_BUILD) {
      void logLine('INFO', `恢复播放：基准重置 @ ${Math.round(posMs)}ms`)
    }
  }
  prevPlaying = playing

  const kind = np.kind ?? ''
  const frozen = playing && kind === 'frozen'
  // 冻结时让时钟停止推进（歌词停在原地，不一路往前跑）；恢复自动继续
  clock.setPlaying(playing && !frozen)

  if (newTrack) {
    // 换歌：直接锚到新曲位置，不拿旧时钟和新曲位置做倒退判断
    clock.seek(posMs)
    seekHoldUntil = 0
    negStreak = 0
    backStreak = 0
    backPos = null
    pausedBase = Number.NaN
  } else if (np.seeked) {
    // 后端检测到可信的进度拖动（我们发的 seek 或用户在播放器里拖的）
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
    // 暂停：分辨"同一份采样又来一遍"和"位置真的变了"。
    // 前者是在重复报旧值，绝不能拿它把时钟往回拽；后者多半是用户拖了进度条。
    const repeated = !Number.isNaN(pausedBase) && Math.abs(posMs - pausedBase) <= 50
    const moved = !Number.isNaN(pausedBase) && !repeated
    pausedBase = posMs
    if (performance.now() >= seekHoldUntil) clock.syncPaused(posMs, moved)
    negStreak = 0
  }

  if (LOG_BUILD) diagSync(posMs, rawMs, playing, np)

  // 这里写"有效状态"（含暂停误报与命令乐观值），不是原始上报
  runtime.playing = playing
  // 进度条/界面读数用估算位置（与歌词同源）；原始上报单独留着给设置页诊断
  runtime.position = np.position
  runtime.rawPosition = rawSec
  runtime.duration = np.duration
  runtime.ncmActive = !!np.ncm_active

  // 封面一直空着（启动时插件还没连上 / SMTC 还没抓到）就每隔一会儿再要一次，
  // 直到拿到或换歌
  if (!runtime.trackCover && runtime.trackTitle && performance.now() - lastCoverTry > 2500) {
    lastCoverTry = performance.now()
    void loadCover(loadToken)
  }
}

/** 演示模式：非 Tauri 环境（浏览器预览 / 调试）下自转 */
function startDemo(): void {
  raw = null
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

/**
 * 浏览器预览里没有 Rust 那边的 WASAPI 采集，音乐响应/律动会一直是空的。
 * 这里造一份假的频谱，调样式时能在浏览器里直接看到效果（只在预览里跑）。
 */
function startDemoViz(): void {
  if (demoVizTimer) return
  demoVizTimer = setInterval(() => {
    const t = performance.now() / 1000
    const n = Math.max(16, Math.min(96, settings.viz.waveBands))
    const b = Array.from({ length: n }, (_, i) => {
      // 低频高、高频低，再叠一层缓慢的鼓点，看着像真的频谱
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
  const off = await listenNative({
    onTrackChanged: (p) => {
      void loadLyric(p as NowPlaying)
    },
    onTick: (p) => handleTick(p as NowPlaying),
    onStopped: () => {
      currentKey = ''
      loadedPrefer = ''
      loadedPick = ''
      loadedQuery = ''
      retryAt = 0
      failCount = 0
      fetching = false
      loadToken++
      raw = null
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
      runtime.trackApp = ''
      runtime.trackCover = ''
      runtime.coverColor = ''
      runtime.source = ''
      runtime.sourceId = ''
      runtime.ncmActive = false
      runtime.notice = '暂无播放中的媒体'
    },
  })

  // 事件只推变化：窗口刚起来时先拉一次快照，别等下一次换歌。
  // 这里要 await：启动流程紧接着就要按「现在有没有曲目」决定词板显不显示，
  // 等异步回调的话 trackTitle 还是空的，会先弹出来再藏（启动闪一下）。
  const np = await getNowPlaying()
  if (np) handleTick(np)

  return off
}

/**
 * 一拍的处理：先校时钟，再看要不要换歌词（事件与兜底轮询共用）。
 *
 * 换歌判断单独放在这里，是因为事件真丢的时候，只有靠轮询把这一步补齐，
 * 否则 doc 永远停在上一首（表现就是"卡在上一句"）。
 */
function handleTick(np: NowPlaying): void {
  // 换歌这一拍要**先冻结**再校时钟。
  //
  // 反过来的话：applyTick 把时钟按新歌的 0 秒重置，词板先拿"上一首的歌词 + 0 秒"
  // 渲染一帧 —— 那一帧正好是第一句，于是切歌瞬间歌词"跳回第一句"，
  // 等新歌词到了再滚回去（用户实测）。先置 loading，Board 的 stageTime 就冻住，
  // 旧歌词原地停在最后一句，新 doc 到位再一起切。
  const key = `${np.title}\u0001${np.artist}`
  const newTrack = key !== currentKey
  if (newTrack) runtime.loading = true
  applyTick(np, newTrack)
  const c = activeChoice(np)
  // 失败后到点自动重试（联网恢复 / 源临时限流恢复了不用手动再点一次）
  const wantRetry = retryAt > 0 && !fetching && Date.now() >= retryAt
  if (
    `${np.title}\u0001${np.artist}` !== currentKey ||
    sourceSig() !== loadedPrefer ||
    c.pick !== loadedPick ||
    c.qsig !== loadedQuery ||
    wantRetry
  ) {
    void loadLyric(np)
  }
}

let pumping = false
let lastPumpAt = 0
let pumpWarnAt = 0

/**
 * 兜底轮询：超过 2 秒没收到播放事件，就自己向后端要一次快照。
 *
 * 任务栏歌词是独立 webview，事件通道断开后时钟只会一路外推 ——
 * 表现正是"卡在上一句、切歌也不换"（日志里心跳照跑、now 一直涨）。
 * 这里补上：长时间没事件时每 600ms 一次 IPC，正常情况一次都不会发。
 */
export async function pumpIfStale(): Promise<void> {
  if (!isTauriEnv() || pumping) return
  const t = performance.now()
  if (t - lastTickAt < 2000) return
  if (t - lastPumpAt < 600) return
  lastPumpAt = t
  pumping = true
  try {
    // 超过 12 秒还没事件，说明不是"偶尔慢一拍"，记一行方便复盘
    if (t - lastTickAt > 12000 && t - pumpWarnAt > 60000) {
      pumpWarnAt = t
      void logLine(
        'WARN',
        `播放事件断了 ${Math.round((t - lastTickAt) / 1000)} 秒，改用快照轮询补上`,
      )
    }
    const np = await getNowPlaying()
    if (np) handleTick(np)
  } catch {
    /* 后端这一拍没给出来，等下一拍 */
  } finally {
    pumping = false
  }
}
