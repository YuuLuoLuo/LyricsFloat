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
import { fetchLyric, getNowPlaying, listenNative, getCover, logLine, currentLabel } from './bridge'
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
  position: number
  playing: boolean
  /** 这一拍检测到进度被拖动（Rust 侧判定，见 read_snapshot 的 seek 检测） */
  seeked?: boolean
  /** 这条 timeline 是不是刚刷新过（age ≤ 2.5s），诊断日志用 */
  fresh?: boolean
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

/**
 * 当前启用的词源（按优先级）。
 *
 * 只把 `enabled` 的传下去：排序留在这里，Rust 那边只管"按这个顺序搜、按这个顺序打平"。
 */
function enabledSources(): LyricSourceSpec[] {
  return settings.lyric.sources
    .filter((s) => s.enabled)
    .map((s) => ({ id: s.id, kind: s.kind, path: s.path ?? '' }))
}

/** 词源组合的签名：顺序、启停、本地路径变了都要重取同一首歌 */
function sourceSig(): string {
  return enabledSources()
    .map((s) => `${s.id}#${s.path}`)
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

  const off = settings.lyric.offsetMs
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
  const prefer = sourceSig()
  const { pick, query, qsig } = activeChoice(np)
  // 词源顺序/启停变了、改了候选、或换了匹配关键词，同一首歌也要重新取一次
  if (sameTrack && prefer === loadedPrefer && pick === loadedPick && qsig === loadedQuery) return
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
  rawChangedAt = 0
  negStreak = 0
  moveStreak = 0
  pausedBase = Number.NaN
  // 换歌时上一条命令的乐观值作废，交给新歌自己的采样
  assumed = null
  const token = ++loadToken

  runtime.trackTitle = np.title
  runtime.trackArtist = np.artist
  runtime.trackAlbum = np.album
  runtime.trackApp = np.app ?? ''
  if (!soft) {
    runtime.trackCover = ''
    runtime.coverColor = ''
    runtime.notice = ''
    runtime.loading = true
    void loadCover(token)
  }

  try {
    beginSearch()
    const payload = await fetchLyric(
      np.title,
      np.artist,
      np.duration,
      enabledSources(),
      pick,
      query,
    )
    if (token !== loadToken) return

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
      void logLine(
        'WARN',
        `歌词为空：${np.title} - ${np.artist}（词源：${specs.map((s) => s.id).join(' → ') || '无'}）`,
      )
      return
    }

    raw = { lrc: payload.lrc, trans: payload.trans, yrc: payload.yrc }
    runtime.doc = buildDoc()
    runtime.source = payload.source
    runtime.sourceId = payload.source_id || ''
    runtime.notice = runtime.doc ? '' : '歌词内容为空'
    void logLine(
      'INFO',
      `歌词已装载：${np.title}（${payload.source}，${runtime.doc?.lines.length ?? 0} 行）`,
    )
  } finally {
    // 只有"最新那次"才能解锁：旧的请求结束不该把新搜索的锁打开
    if (token === loadToken) {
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
  for (let i = 0; i < 4; i++) {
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
let rawChangedAt = 0
let lastAdvanceAt = 0
/**
 * 最近一次真正收到 tick 的时刻（performance.now）。
 *
 * 任务栏歌词窗口是独立 webview，事件偶发会断（窗口被重排、IPC 卡住之类），
 * 断了以后时钟只会一路外推：同一句歌词一直挂着、切歌也不换。用这个时间戳
 * 判定"多久没吃上饭了"，超时就自己拉一次快照（见 pumpIfStale）。
 */
let lastTickAt = 0
/** 连续几次采样都说"我们比播放器超前" */
let negStreak = 0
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

function diagSync(
  posMs: number,
  rawMs: number,
  extrap: number,
  playing: boolean,
  np: NowPlaying,
): void {
  const now = performance.now()
  const shown = clock.read()
  const diff = shown - posMs
  const gap = diagAt ? Math.round(now - diagAt) : 0
  // 偏差大时立刻记，但最多每秒一行：持续偏着的时候不该把日志刷爆
  const force = Math.abs(diff) > 250 && gap >= 1000
  if (!force && gap < 8000) return
  diagAt = now
  void logLine(
    'INFO',
    `同步 上报=${Math.round(posMs)}ms 时钟=${Math.round(shown)}ms 差=${Math.round(diff)}ms` +
      ` raw=${Math.round(rawMs)}ms 外推=${Math.round(extrap)}ms gap=${gap}ms w=${roleTag}` +
      ` play=${playing ? 1 : 0} seek=${np.seeked ? 1 : 0} fresh=${np.fresh ? 1 : 0}`,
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
 * 调用方只负责传目标毫秒数，位置读数（`runtime.position`）保持真实 —— 设置页
 * 靠它和「时钟」两个读数对不上时定位问题，不要在这里伪造。
 */
export function markUserSeek(posMs: number): void {
  clock.seek(posMs)
  seekHoldUntil = performance.now() + SEEK_HOLD_MS
  // 辅助状态一起清：否则"上一拍 raw"会把 seek 后的采样判成 timeline 滞后
  lastRawMs = Number.NaN
  negStreak = 0
  pausedBase = Number.NaN
}

/** seek 被播放器拒绝时立刻结束保护窗口，让真实位置把时钟拉回去 */
export function clearSeekHold(): void {
  seekHoldUntil = 0
}

/**
 * 用采样校准时钟。
 *
 * 正向（我们落后）照旧：超 400ms 直接跳，120~400ms 走 drift 平滑。
 *
 * 反向（我们超前）必须慎重，但也不能永远不理：以前一律忽略，
 * 于是"启动时锚在一个旧位置上"就再也回不来了 —— 因为之后两边都按 1× 走，
 * 差值恒定，永远等不到一次正向修正。现在让它连 3 次都说超前才回锚，
 * 单次滞后（timeline 落后于实际）仍然被忽略，不会重现"两句抽搐"。
 */
function calibrate(posMs: number, playing: boolean): void {
  // 用户刚拖过进度条：播放器可能还没接受、或者还没刷新 timeline，报的是旧位置。
  // 保护窗口内不校准，让时钟按用户拖到的位置自己走。
  if (performance.now() < seekHoldUntil) return

  const diff = posMs - clock.read()
  if (diff < -500) {
    if (diff < -8000 || ++negStreak >= 3) {
      clock.seek(posMs)
      negStreak = 0
    }
    return
  }
  negStreak = 0
  clock.sync(posMs)
}

function applyTick(np: NowPlaying): void {
  const now = performance.now()
  lastTickAt = now
  // SMTC 的 Position 单位是**秒**，歌词时间轴和时钟一律用**毫秒**。
  const rawMs = Math.max(0, np.position * 1000)

  // 播放器没刷新 timeline 时 position 会停住不动。这时候直接拿它校准，
  // 时钟就被按到"几秒前"的位置；而且之后两边都按 1× 往前走，
  // 这个偏移永远对不回来 —— 正是"偶尔不同步、且不会自己好"的来源。
  // 所以记下这个数值第一次出现的时刻，按经过的时间补足。
  const changed = rawMs !== lastRawMs
  if (changed) {
    const firstSeen = Number.isNaN(lastRawMs)
    lastRawMs = rawMs
    rawChangedAt = now
    if (!firstSeen) {
      lastAdvanceAt = now
      if (!np.playing) moveStreak++
    }
  }
  if (np.playing) moveStreak = 0

  // 以前用「2.5 秒内进度动过」推断在播 —— 播放器报暂停后那 2.5 秒时钟照样外推，
  // 歌词先滑到下一句，等推断结束时再回锚，看着就是"弹回去"。
  // 现在直接信播放器的暂停状态；只有那种播放中也报 Paused 的播放器
  // （位置却一直在前进）才在连续两次前进后重新认定在播。
  const misreport = !np.playing && moveStreak >= 2 && now - lastAdvanceAt < 2000
  lastReportedPlaying = np.playing
  let playing = np.playing || misreport

  // 媒体命令刚发成功：先按命令结果走，别干等播放器回报。
  //
  // 有的播放器（网易云）接受 TryTogglePlayPauseAsync 后要 10 秒才刷新 SMTC 的
  // PlaybackStatus，这期间它其实已经在放了。只信上报的话，图标弹回暂停、
  // 词板也跟着停，用户以为"点了没反应"。窗口到期或上报追上就交还给真实值。
  if (assumed) {
    if (now >= assumed.until || np.playing === assumed.playing) {
      assumed = null
    } else {
      playing = assumed.playing
    }
  }

  // 从暂停恢复：**必须重置外推基准**。
  //
  // 暂停期间 raw 一直不变，`rawChangedAt` 就停在上次进度跳变的时刻。一恢复播放，
  // `now - rawChangedAt` 是整段暂停的时长，位置会被直接推到片尾（落在"尾奏"区间，
  // 一句都不画），等播放器真刷新 timeline 再猛地跳回来 —— 表现就是
  // "点了播放歌词不显示 / 对不上"。恢复这一拍从"现在"重新起算才对。
  if (playing && !prevPlaying) {
    lastRawMs = rawMs
    rawChangedAt = now
    lastAdvanceAt = now
    pausedBase = Number.NaN
    negStreak = 0
    if (LOG_BUILD) {
      void logLine('INFO', `恢复播放：外推基准重置 @ ${Math.round(rawMs)}ms`)
    }
  }
  prevPlaying = playing

  // 播放器把位置停在一个值上不动（缓冲、断网、加载中）时，别拿它当基准一路外推：
  // 那会让软件里的时钟自己往前跑，而 SMTC 的进度条还停在 0（用户实测）。
  // 4 秒是"真的停住了"和"这个播放器刷新得慢"之间的分界；正常播放器 1 秒级刷新。
  const stalled = playing && now - rawChangedAt > 4000 && rawChangedAt > 0
  const extrap = playing && !stalled ? now - rawChangedAt : 0
  const posMs = playing && !stalled ? rawMs + extrap : rawMs

  // 先定"在不在播"，再校准：顺序反过来时，播放器误报 Paused 会让
  // 时钟走"暂停"分支，每 250ms 硬跳一次，歌词就来回抽搐。
  clock.setPlaying(playing)

  // 播放器侧检测到进度被拖（我们发的 seek、或用户在播放器里拖的都算）：
  // 直接回锚。否则要等"连 3 拍都说超前"（≈0.75 秒）才对齐，这段时间歌词还停在旧句上。
  if (np.seeked) {
    clock.seek(posMs)
    seekHoldUntil = Math.max(seekHoldUntil, performance.now() + 600)
    negStreak = 0
    pausedBase = Number.NaN
  } else if (playing) {
    pausedBase = Number.NaN
    calibrate(posMs, true)
  } else {
    // 暂停：分辨"同一份采样又来一遍"和"位置真的变了"。
    // 前者是在重复报旧值，绝不能拿它把时钟往回拽；后者多半是用户拖了进度条。
    const repeated = !Number.isNaN(pausedBase) && Math.abs(posMs - pausedBase) <= 50
    const moved = !Number.isNaN(pausedBase) && !repeated
    pausedBase = posMs
    // 暂停态同理：保护窗口内先按用户拖到的位置停着，别被旧采样拽回去
    if (performance.now() >= seekHoldUntil) clock.syncPaused(posMs, moved)
    negStreak = 0
  }

  if (LOG_BUILD) diagSync(posMs, rawMs, extrap, playing, np)

  // 这里写"有效状态"（含暂停误报与命令乐观值），不是原始上报：
  // 图标、词板显隐、暂停自动隐藏都读它，读原始值就会在播放器回报慢时集体装死。
  // 位置 `runtime.position` 仍然保持播放器原值，设置页靠它和时钟两个读数定位问题。
  runtime.playing = playing
  runtime.position = np.position
  runtime.duration = np.duration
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
      raw = null
      lastRawMs = Number.NaN
      rawChangedAt = 0
      lastAdvanceAt = 0
      negStreak = 0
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
      runtime.notice = '暂无播放中的媒体'
    },
  })

  // 事件只推变化：窗口刚起来时先拉一次快照，别等下一次换歌
  void getNowPlaying().then((np) => {
    if (!np) return
    handleTick(np)
  })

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
  if (key !== currentKey) runtime.loading = true
  applyTick(np)
  const c = activeChoice(np)
  if (
    `${np.title}\u0001${np.artist}` !== currentKey ||
    sourceSig() !== loadedPrefer ||
    c.pick !== loadedPick ||
    c.qsig !== loadedQuery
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
