/**
 * 新年彩蛋（仅设置窗口）。
 *
 * Tauri 下由 Rust `season_status` 判定：在线校时、仓库副标题拉取与缓存都在后端；
 * 浏览器预览（非 Tauri）本地按同一规则算时间，方便调样式。
 * 开发预览可用 `?season=2027-01-01T00:00` 或 `?season=off` 强制指定（仅 DEV 生效）。
 */
import { ref } from 'vue'
import { isTauri, seasonStatus } from './bridge'

export interface SeasonInfo {
  active: boolean
  year: number
  subtitle: string
}

export const season = ref<SeasonInfo>({ active: false, year: 0, subtitle: '' })

/** 浏览器预览用的默认副标题（正式环境走仓库文件） */
const DEMO_SUBTITLE = '愿新岁胜旧年，所求皆如愿'

interface Parts {
  year: number
  month: number
  day: number
  hour: number
  minute: number
  second: number
}

function seasonYear(p: Parts): number {
  if (p.month === 12 && p.day === 31 && p.hour >= 21) return p.year + 1
  if (p.month === 1 && p.day <= 3) return p.year
  return 0
}

function parseParts(v: string): Parts | null {
  const m = /^(\d{4})-(\d{1,2})-(\d{1,2})(?:[T ](\d{1,2}):(\d{2})(?::(\d{2}))?)?/.exec(v.trim())
  if (!m) return null
  return {
    year: Number(m[1]),
    month: Number(m[2]),
    day: Number(m[3]),
    hour: m[4] !== undefined ? Number(m[4]) : 12,
    minute: m[5] !== undefined ? Number(m[5]) : 0,
    second: m[6] !== undefined ? Number(m[6]) : 0,
  }
}

/** 仅开发环境生效的调试入口 */
function devOverride(): SeasonInfo | null {
  if (!import.meta.env.DEV) return null
  let q = ''
  try {
    q = new URLSearchParams(window.location.search).get('season') || ''
  } catch {
    return null
  }
  if (!q) return null
  if (q.toLowerCase() === 'off') return { active: false, year: 0, subtitle: '' }
  const p = parseParts(q)
  if (!p) return null
  const y = seasonYear(p)
  return y ? { active: true, year: y, subtitle: DEMO_SUBTITLE } : { active: false, year: 0, subtitle: '' }
}

function localSeason(): SeasonInfo {
  const d = new Date()
  const y = seasonYear({
    year: d.getFullYear(),
    month: d.getMonth() + 1,
    day: d.getDate(),
    hour: d.getHours(),
    minute: d.getMinutes(),
    second: d.getSeconds(),
  })
  return y ? { active: true, year: y, subtitle: DEMO_SUBTITLE } : { active: false, year: 0, subtitle: '' }
}

export async function refreshSeason(): Promise<void> {
  const ov = devOverride()
  if (ov) {
    season.value = ov
    return
  }
  if (!isTauri) {
    season.value = localSeason()
    return
  }
  const s = await seasonStatus()
  if (!s) return
  season.value = {
    active: !!s.active,
    year: s.year || 0,
    subtitle: s.subtitle || '',
  }
}

let timer: ReturnType<typeof setInterval> | null = null

/** 挂载时启动：立即刷新一次 + 每 20 秒轮询（跨过边界自动开关） */
export function startSeasonPolling(): () => void {
  void refreshSeason()
  if (timer) clearInterval(timer)
  timer = setInterval(() => void refreshSeason(), 20_000)
  return () => {
    if (timer) {
      clearInterval(timer)
      timer = null
    }
  }
}
