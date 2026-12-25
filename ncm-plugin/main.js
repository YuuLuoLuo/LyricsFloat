/*
 * LyricsFloat 网易云增强 —— BetterNCM v1 数据桥插件
 *
 * 只做两件事：
 *   1. 读取网易云当前曲目 / 播放状态 / 原生歌词，经本机回环 WebSocket 推给 LyricsFloat；
 *   2. 接收 LyricsFloat 的播放控制命令（play/pause/toggle/prev/next/seek）并回执。
 *
 * 不联网上传任何数据；只连接本机 127.0.0.1 的桥接端口，令牌来自本机发现文件。
 * 插件设置里只有一个总开关「启用数据桥」，关闭后不推送数据、不执行控制。
 */
;(function () {
  'use strict'
  var previous = window.__lyricsfloat_bridge
  if (previous && previous.dispose) {
    try { previous.dispose() } catch (e) {}
  }

  // BetterNCM 把入口脚本包在带 plugin 参数的作用域里执行，不保证挂在 window 上
  var pluginRef = null
  try {
    if (typeof plugin !== 'undefined' && plugin) pluginRef = plugin
    else if (typeof window !== 'undefined' && window.plugin) pluginRef = window.plugin
  } catch (e) {}

  var VERSION = '1.0.2'
  var STORAGE_KEY = 'lyricsfloat_bridge_enabled'
  var DISCOVERY_NAME = 'bridge.json'

  var disposed = false
  var ws = null
  var discovery = null
  var enabled = true
  try {
    var raw = localStorage.getItem(STORAGE_KEY)
    enabled = raw !== '0' && raw !== 'false'
  } catch (e) {}
  var timers = []
  var lastTrack = null          // { songId, title, artist, album, coverUrl, durationMs, pureMusic }
  var lastState = null
  var lastLyricFor = ''
  var lyricCache = null         // { songId, lrc, tlyric, yrc, romalrc, pureMusic, status }
  var detailCache = {}          // songId -> { title, artist, album, coverUrl, durationMs }
  var helper = null
  var helperTried = false
  var wsRetry = null
  var pingTimer = null
  var tickTimer = null
  var lastSentStateAt = 0
  var diagAt = 0

  // 原生播放器事件（audioplayer）：Load / PlayProgress / PlayState
  // state: 1 播放中，2 暂停（与客户端内置桌面歌词一致）
  var audioEv = { known: false, playing: false, posRaw: 0, durRaw: 0, at: 0 }

  function log() {
    try {
      var args = ['[LyricsFloat桥]'].concat([].slice.call(arguments))
      console.log.apply(console, args)
    } catch (e) {}
  }

  function later(fn, ms) {
    var t = setTimeout(function () {
      if (!disposed) fn()
    }, ms)
    timers.push(t)
    return t
  }

  function interval(fn, ms) {
    var t = setInterval(function () {
      if (!disposed) fn()
    }, ms)
    timers.push(t)
    return t
  }

  /* ------------------------------------------------------------ 读取本机发现文件 */

  async function readText(path) {
    try {
      if (typeof betterncm !== 'undefined' && betterncm.fs && betterncm.fs.readFileText) {
        return await betterncm.fs.readFileText(path)
      }
    } catch (e) {}
    try {
      if (typeof betterncm !== 'undefined' && betterncm.fs && betterncm.fs.readFile) {
        var blob = await betterncm.fs.readFile(path)
        if (blob && blob.text) return await blob.text()
        if (typeof blob === 'string') return blob
      }
    } catch (e) {}
    try {
      if (typeof betterncm_native !== 'undefined' && betterncm_native.fs && betterncm_native.fs.readFileText) {
        return await betterncm_native.fs.readFileText(path)
      }
    } catch (e) {}
    try {
      if (window.legacyNativeCmder) {
        var cmder = legacyNativeCmder('fs')
        if (cmder && typeof cmder.call === 'function') {
          return await cmder.call('readFileText', path)
        }
      }
    } catch (e) {}
    return null
  }

  async function loadDiscovery() {
    var dir = ''
    try { dir = (pluginRef && (pluginRef.pluginPath || pluginRef.plugin_path)) || '' } catch (e) {}
    dir = String(dir || '').replace(/[\\/]+$/, '')
    var paths = []
    if (dir) paths.push(dir + '/' + DISCOVERY_NAME)
    paths.push('C:/betterncm/ncm-bridge.json')
    for (var i = 0; i < paths.length; i++) {
      var txt = await readText(paths[i])
      if (!txt) continue
      try {
        var info = JSON.parse(String(txt))
        if (info && info.port && info.token) return info
      } catch (e) {}
    }
    return null
  }

  /* ------------------------------------------------------------ 连接本机桥 */

  function wsSend(obj) {
    if (!ws || ws.readyState !== 1) return false
    try {
      ws.send(JSON.stringify(obj))
      return true
    } catch (e) {
      return false
    }
  }

  function sendHello() {
    if (!ws || ws.readyState !== 1 || !discovery) return
    wsSend({
      type: 'hello',
      token: discovery.token,
      pluginVersion: VERSION,
      ncmVersion: ncmVersion(),
      enabled: enabled,
    })
  }

  function ncmVersion() {
    try {
      if (window.betterncm && betterncm.ncm && betterncm.ncm.getNCMVersion) {
        return String(betterncm.ncm.getNCMVersion())
      }
    } catch (e) {}
    return ''
  }

  async function connect() {
    if (disposed) return
    discovery = await loadDiscovery()
    if (!discovery) {
      later(connect, 2000)
      return
    }
    try {
      ws = new WebSocket('ws://127.0.0.1:' + discovery.port + '/')
    } catch (e) {
      later(connect, 2500)
      return
    }
    ws.onopen = function () {
      log('已连接本机桥', discovery.port)
      // 重连后把当前曲目/状态/歌词重新推一遍
      lastTrack = null
      lastState = null
      lastLyricFor = ''
      sendHello()
    }
    ws.onmessage = function (ev) {
      var msg = null
      try { msg = JSON.parse(ev.data) } catch (e) { return }
      if (!msg || msg.type !== 'cmd') return
      handleCommand(msg)
    }
    ws.onclose = function () {
      ws = null
      if (!disposed) later(connect, 2000)
    }
    ws.onerror = function () {
      try { if (ws) ws.close() } catch (e) {}
    }
  }

  async function handleCommand(msg) {
    if (!enabled) {
      wsSend({ type: 'ack', id: msg.id, ok: false, error: '插件数据桥开关已关闭' })
      return
    }
    try {
      var ok = await doControl(msg.kind, msg.positionMs)
      wsSend({ type: 'ack', id: msg.id, ok: !!ok, error: ok ? '' : '客户端未确认操作' })
    } catch (e) {
      wsSend({ type: 'ack', id: msg.id, ok: false, error: String((e && e.message) || e) })
    }
  }

  /* ------------------------------------------------------------ 客户端接口适配 */

  function setupNativeAudio() {
    try {
      if (typeof legacyNativeCmder === 'undefined' || !legacyNativeCmder ||
        typeof legacyNativeCmder.appendRegisterCall !== 'function') return
      legacyNativeCmder.appendRegisterCall('Load', 'audioplayer', function (_, info) {
        if (!info) return
        var d = Number(info.duration)
        if (isFinite(d) && d > 0) audioEv.durRaw = d
      })
      legacyNativeCmder.appendRegisterCall('PlayProgress', 'audioplayer', function (_, progress) {
        var p = Number(progress)
        if (!isFinite(p) || p < 0) return
        // 进度在推进说明正在播放：PlayState 事件漏发时也能判定
        if (p !== audioEv.posRaw && audioEv.at && Date.now() - audioEv.at < 3000) {
          audioEv.known = true
          audioEv.playing = true
        }
        audioEv.posRaw = p
        audioEv.at = Date.now()
      })
      legacyNativeCmder.appendRegisterCall('PlayState', 'audioplayer', function (_, __, state) {
        audioEv.known = true
        audioEv.playing = state === 1
        audioEv.at = Date.now()
      })
    } catch (e) {}
  }

  /** 原生事件里的进度/时长单位可能是秒，也可能是毫秒，按数量级归一成毫秒 */
  function audioRawToMs(v, refDur) {
    if (!isFinite(v) || v < 0) return 0
    if (refDur > 10000) return v
    if (refDur > 0 && v > refDur * 1.5) return v
    return v * 1000
  }

  function nativeAudioState() {
    if (!audioEv.known && !audioEv.at) return null
    var durMs = audioRawToMs(audioEv.durRaw, audioEv.durRaw)
    var posMs = audioRawToMs(audioEv.posRaw, audioEv.durRaw)
    if (audioEv.playing && audioEv.at) {
      posMs += Date.now() - audioEv.at
    }
    if (durMs > 0 && posMs > durMs) posMs = durMs
    return {
      known: audioEv.known,
      playing: !!audioEv.playing,
      positionMs: Math.max(0, posMs),
      durationMs: durMs,
    }
  }

  /** 2.10.x：客户端是 React + dva，播放状态在根组件的 app._models（namespace 'playing'）里 */
  function findAppModels() {
    try {
      var rootEl = document.querySelector('#root > *') || document.querySelector('#root')
      if (!rootEl) return null
      var keys = Object.keys(rootEl)
      var instKey = ''
      for (var i = 0; i < keys.length; i++) {
        if (keys[i].indexOf('__reactInternalInstance$') === 0 || keys[i].indexOf('__reactFiber$') === 0) {
          instKey = keys[i]
          break
        }
      }
      if (!instKey) return null
      var top = rootEl[instKey]
      while (top && top.return) top = top.return
      var queue = [top]
      var seen = 0
      while (queue.length && seen++ < 4000) {
        var f = queue.shift()
        if (!f) continue
        var props = f.memoizedProps || f.pendingProps
        if (props) {
          if (props.app && props.app._models) return props.app._models
          var ch = props.children
          if (Array.isArray(ch)) {
            for (var j = 0; j < ch.length; j++) {
              var pj = ch[j] && ch[j].props
              if (pj && pj.app && pj.app._models) return pj.app._models
            }
          } else if (ch && ch.props && ch.props.app && ch.props.app._models) {
            return ch.props.app._models
          }
        }
        if (f.child) queue.push(f.child)
        if (f.sibling) queue.push(f.sibling)
      }
    } catch (e) {}
    return null
  }

  function readFromModels() {
    var models = findAppModels()
    if (!models || !models.length) return null
    var st = null
    for (var i = 0; i < models.length; i++) {
      var m = models[i]
      if (!m || m.namespace !== 'playing' || !m.state) continue
      st = m.state
      break
    }
    if (!st) return null
    var res = st.currentSong || st.song || st.resource || st.playing || null
    var id = st.resourceTrackId || st.trackId || st.songId || st.currentSongId ||
      (res && (res.id || res.songId)) || ''
    if (!id) return null
    var dur = Number(st.resourceDuration || st.duration || st.durationMs || (res && (res.duration || res.dt)) || 0)
    var pos = Number(st.playedTime || st.position || st.currentTime || 0)
    if (pos > 0 && dur > 0 && pos < dur / 50) pos = pos * 1000
    return {
      songId: String(id),
      title: (st.resourceName || st.name || (res && res.name) || ''),
      artist: (st.resourceArtist || st.artist || artistsOf(res) || ''),
      album: (st.resourceAlbum || st.album || (res && ((res.al && res.al.name) || (res.album && res.album.name))) || ''),
      coverUrl: (st.resourceCoverUrl || st.coverUrl || (res && coverOf(res)) || ''),
      durationMs: dur,
      pureMusic: false,
      playing: typeof st.playing === 'boolean' ? st.playing : false,
      positionMs: Math.max(0, pos),
      rate: 1,
    }
  }

  function findWebpackHelper() {
    if (helper) return helper
    if (helperTried) return null
    helperTried = true
    try {
      var wp = window.webpackJsonp
      if (!Array.isArray(wp)) return null
      var key = 'lf_' + Date.now()
      var req = null
      // webpackJsonp.push([chunkIds, modules, executeIds])：借注入的模块拿到 require
      var mods = {}
      mods[key] = function (m, e, r) { req = r }
      wp.push([[key], mods, [[key]]])
      if (!req || !req.m) return null
      var ids = Object.keys(req.m || {})
      for (var i = 0; i < ids.length; i++) {
        var src = ''
        try { src = String(req.m[ids[i]]) } catch (e) { continue }
        if (src.indexOf('getStore') < 0 || src.indexOf('getDispatch') < 0) continue
        var ex = null
        try { ex = req(ids[i]) } catch (e) { continue }
        if (!ex || typeof ex !== 'object') continue
        var vals = Object.keys(ex)
        for (var j = 0; j < vals.length; j++) {
          var v = ex[vals[j]]
          if (v && typeof v.getStore === 'function' && typeof v.getDispatch === 'function') {
            helper = v
            return helper
          }
        }
      }
    } catch (e) {}
    return null
  }

  function storeState() {
    var h = findWebpackHelper()
    if (!h) return null
    try { return h.getStore() } catch (e) { return null }
  }

  function dispatch(type, payload) {
    var h = findWebpackHelper()
    if (!h) return false
    try {
      h.getDispatch()({ type: type, payload: payload || {} })
      return true
    } catch (e) {
      return false
    }
  }

  function artistsOf(x) {
    if (!x) return ''
    var list = x.ar || x.artists || x.resourceArtists || x.singer || []
    if (!Array.isArray(list) || !list.length) return String(x.artist || x.artistName || '')
    return list.map(function (a) { return a && (a.name || a) }).filter(Boolean).join(' / ')
  }

  function coverOf(x) {
    if (!x) return ''
    var al = x.al || x.album || {}
    if (al && al.picUrl) return al.picUrl
    if (x.coverUrl) return x.coverUrl
    var id = (al && al.pic) || x.pic || x.coverId || ''
    if (id) return 'https://p1.music.126.net/' + id + '.jpg'
    return ''
  }

  /** 从常见状态对象形态里拆出曲目与播放状态 */
  function readFromStateObject(st) {
    if (!st || typeof st !== 'object') return null
    var candidates = []
    if (st.playing && typeof st.playing === 'object') candidates.push(st.playing)
    if (st.player && typeof st.player === 'object') candidates.push(st.player)
    if (st.playState && typeof st.playState === 'object') candidates.push(st.playState)
    // 3.x 形态：playing.resourceTrackId ...
    for (var i = 0; i < candidates.length; i++) {
      var p = candidates[i]
      var cur = p.curPlaying || p.currentSong || p.playing || p.track || null
      var res = cur && (cur.track || cur)
      var id = p.resourceTrackId || p.songId || p.currentSongId || p.trackId ||
        (res && (res.id || res.songId)) || ''
      if (!id && !res) continue
      var playing = false
      if (typeof p.playing === 'boolean') playing = p.playing
      else if (typeof p.playingState === 'number') playing = p.playingState === 2
      else if (typeof p.playState === 'number') playing = p.playState === 2
      var dur = 0
      if (res) dur = Number(res.duration || res.dt || 0)
      if (Number.isFinite(Number(p.resourceDuration))) dur = Number(p.resourceDuration) * 1000
      if (Number.isFinite(Number(p.currentTime))) dur = dur || Number(p.durationMs || 0)
      var pos = 0
      if (Number.isFinite(Number(p.position))) pos = Number(p.position)
      else if (Number.isFinite(Number(p.currentTime))) pos = Number(p.currentTime)
      else if (Number.isFinite(Number(p.playedTime))) pos = Number(p.playedTime)
      else if (Number.isFinite(Number(p.progress))) pos = Number(p.progress)
      if (pos < 1000 && pos > 0 && dur > 100000) pos = pos * 1000
      return {
        songId: String(id || ''),
        title: (p.resourceName || (res && res.name) || p.name || ''),
        artist: artistsOf(res) || artistsOf(p),
        album: ((res && ((res.al && res.al.name) || (res.album && res.album.name) || res.albumName)) ||
          (p.resourceAlbum && p.resourceAlbum.name) || p.album || ''),
        coverUrl: coverOf(res) || coverOf(p),
        durationMs: dur || Number(p.durationMs || 0),
        pureMusic: false,
        playing: playing,
        positionMs: Math.max(0, pos),
        rate: Number(p.playingSpeed || p.speed || 1) || 1,
      }
    }
    return null
  }

  function readAudioElement() {
    try {
      var a = document.querySelector('audio')
      if (!a) return null
      return {
        playing: !a.paused && !a.ended,
        positionMs: Math.max(0, Number(a.currentTime || 0) * 1000),
        durationMs: Number.isFinite(Number(a.duration)) ? Number(a.duration) * 1000 : 0,
        rate: Number(a.playbackRate || 1) || 1,
      }
    } catch (e) {
      return null
    }
  }

  function titleFromDocument() {
    var t = String(document.title || '').replace(/\s*-\s*网易云音乐\s*$/, '').trim()
    if (!t || t === '网易云音乐') return { title: '', artist: '' }
    // 常见格式：歌名 - 歌手
    var i = t.lastIndexOf(' - ')
    if (i > 0) return { title: t.slice(0, i).trim(), artist: t.slice(i + 3).trim() }
    return { title: t, artist: '' }
  }

  async function fetchJson(url) {
    try {
      var r = await fetch(url, { credentials: 'include' })
      if (!r.ok) return null
      return await r.json()
    } catch (e) {
      return null
    }
  }

  async function searchSongId(title, artist) {
    if (!title) return null
    var q = encodeURIComponent((title + ' ' + artist).trim())
    var r = await fetchJson('https://music.163.com/api/cloudsearch/pc?s=' + q + '&type=1&limit=1')
    var s = r && r.result && r.result.songs && r.result.songs[0]
    return s ? s : null
  }

  async function fetchTrackDetail(songId) {
    if (!songId) return null
    if (detailCache[songId]) return detailCache[songId]
    var r = await fetchJson('https://music.163.com/api/v3/song/detail?c=' + encodeURIComponent(JSON.stringify([{ id: songId }])))
    var s = r && r.songs && r.songs[0]
    if (!s) {
      r = await fetchJson('https://music.163.com/api/song/detail?ids=' + encodeURIComponent('[' + songId + ']'))
      s = r && r.songs && r.songs[0]
    }
    if (!s) return null
    var d = {
      title: s.name || '',
      artist: artistsOf(s),
      album: (s.al && s.al.name) || (s.album && s.album.name) || '',
      coverUrl: coverOf(s),
      durationMs: Number(s.dt || s.duration || 0),
    }
    detailCache[songId] = d
    return d
  }

  async function fetchLyric(songId) {
    if (!songId) return { songId: '', lrc: '', tlyric: '', yrc: '', romalrc: '', pureMusic: false, status: 'fail' }
    var r = await fetchJson('https://music.163.com/api/song/lyric/v1?id=' + encodeURIComponent(songId) +
      '&lv=-1&tv=-1&rv=-1&yv=-1&ytv=-1&yrv=-1&cp=false')
    if (!r) {
      r = await fetchJson('https://music.163.com/api/song/lyric?id=' + encodeURIComponent(songId) + '&lv=-1&tv=-1&kv=-1')
    }
    if (!r) return { songId: songId, lrc: '', tlyric: '', yrc: '', romalrc: '', pureMusic: false, status: 'fail' }
    var lrc = (r.lrc && r.lrc.lyric) || ''
    var tlyric = (r.tlyric && r.tlyric.lyric) || ''
    var yrc = (r.yrc && r.yrc.lyric) || ''
    var romalrc = (r.romalrc && r.romalrc.lyric) || ''
    var pure = !!r.nolyric || !!r.uncollected ||
      (!lrc.trim() && !yrc.trim()) ||
      /^(\[00:00\.0+\])?\s*纯音乐[，,。.\s]*(请欣赏)?\s*$/.test(lrc.trim())
    return {
      songId: songId,
      lrc: lrc,
      tlyric: tlyric,
      yrc: yrc,
      romalrc: romalrc,
      pureMusic: pure,
      status: pure ? 'pure' : (lrc.trim() || yrc.trim() ? 'ready' : 'fail'),
    }
  }

  async function readPlayer() {
    // 0) 2.10.x React/dva 播放模型
    var mp = readFromModels()
    if (mp && mp.songId) {
      if (!mp.title || !mp.artist || !mp.coverUrl || !mp.durationMs) {
        var dm = await fetchTrackDetail(mp.songId)
        if (dm) {
          mp.title = mp.title || dm.title
          mp.artist = mp.artist || dm.artist
          mp.album = mp.album || dm.album
          mp.coverUrl = mp.coverUrl || dm.coverUrl
          mp.durationMs = mp.durationMs || dm.durationMs
        }
      }
      return mp
    }
    // 1) 3.x / 2.x webpack store
    var st = storeState()
    if (st) {
      var got = readFromStateObject(st)
      if (got && got.songId) {
        if (!got.title) {
          var d = await fetchTrackDetail(got.songId)
          if (d) { got.title = d.title; got.artist = got.artist || d.artist; got.album = got.album || d.album; got.coverUrl = got.coverUrl || d.coverUrl; got.durationMs = got.durationMs || d.durationMs }
        }
        return got
      }
    }
    // 2) 音频元素 + 页面标题 / 搜索兜底
    var audio = readAudioElement()
    if (!audio) return null
    var meta = titleFromDocument()
    var songId = ''
    var detail = null
    if (meta.title) {
      var s = await searchSongId(meta.title, meta.artist)
      if (s) {
        songId = String(s.id || '')
        detail = {
          title: s.name || meta.title,
          artist: artistsOf(s) || meta.artist,
          album: (s.al && s.al.name) || '',
          coverUrl: coverOf(s),
          durationMs: Number(s.dt || 0) || audio.durationMs,
        }
      }
    }
    if (!songId && !meta.title) return null
    return {
      songId: songId || ('title:' + meta.title + '\u0001' + meta.artist),
      title: (detail && detail.title) || meta.title,
      artist: (detail && detail.artist) || meta.artist,
      album: (detail && detail.album) || '',
      coverUrl: (detail && detail.coverUrl) || '',
      durationMs: (detail && detail.durationMs) || audio.durationMs,
      pureMusic: false,
      playing: audio.playing,
      positionMs: audio.positionMs,
      rate: audio.rate,
    }
  }

  function tryCall(obj, names, args) {
    if (!obj) return undefined
    for (var i = 0; i < names.length; i++) {
      var n = names[i]
      try {
        if (typeof obj[n] === 'function') return obj[n].apply(obj, args || [])
      } catch (e) {}
    }
    return undefined
  }

  async function doControl(kind, positionMs) {
    var audio = document.querySelector('audio')
    var nativePlayer = null
    try {
      if (window.legacyNativeCmder) nativePlayer = legacyNativeCmder('player')
    } catch (e) {}

    if (kind === 'play' || kind === 'pause' || kind === 'toggle') {
      var want = kind === 'play' ? true : kind === 'pause' ? false : null
      // webpack 派发
      if (want === true) dispatch('playing/resume')
      else if (want === false) dispatch('playing/pause')
      else dispatch('playing/resume')
      var r = tryCall(nativePlayer, want === true ? ['play', 'resume'] : want === false ? ['pause'] : ['toggle', 'togglePlay'], [])
      if (r && typeof r.then === 'function') await r
      if (audio) {
        try {
          if (want === true) await audio.play()
          else if (want === false) audio.pause()
          else if (audio.paused) await audio.play(); else audio.pause()
          return true
        } catch (e) {}
      }
      return !!r || true
    }
    if (kind === 'next') {
      dispatch('playingList/jump2Track', { flag: 1, type: 'call' })
      var rn = tryCall(nativePlayer, ['next', 'skipNext', 'playNext'], [])
      if (rn && typeof rn.then === 'function') await rn
      return true
    }
    if (kind === 'prev') {
      dispatch('playingList/jump2Track', { flag: -1, type: 'call' })
      var rp = tryCall(nativePlayer, ['prev', 'previous', 'skipPrev', 'playPrev'], [])
      if (rp && typeof rp.then === 'function') await rp
      return true
    }
    if (kind === 'seek') {
      var ms = Math.max(0, Number(positionMs) || 0)
      var rs = tryCall(nativePlayer, ['seek', 'setPosition'], [ms])
      if (rs && typeof rs.then === 'function') await rs
      if (audio) {
        try { audio.currentTime = ms / 1000; return true } catch (e) {}
      }
      return false
    }
    return false
  }

  /* ------------------------------------------------------------ 数据推送循环 */

  function sendTrackIfChanged(track) {
    var key = track.songId + '\u0001' + track.title + '\u0001' + track.artist + '\u0001' + Math.round(track.durationMs / 1000)
    if (lastTrack && lastTrack.key === key) return
    lastTrack = { key: key, songId: track.songId }
    wsSend({
      type: 'track',
      songId: track.songId,
      title: track.title,
      artist: track.artist,
      album: track.album,
      coverUrl: track.coverUrl,
      durationMs: track.durationMs,
      pureMusic: !!track.pureMusic,
    })
    if (track.songId && track.songId.indexOf('title:') !== 0) {
      if (lastLyricFor !== track.songId) {
        lastLyricFor = track.songId
        lyricCache = null
        // 先告诉桥"正在获取"，再异步请求歌词
        wsSend({ type: 'lyric', songId: track.songId, lrc: '', tlyric: '', yrc: '', romalrc: '', pureMusic: false, status: 'fetching' })
        fetchLyric(track.songId).then(function (res) {
          if (disposed || lastLyricFor !== res.songId) return
          lyricCache = res
          wsSend({
            type: 'lyric',
            songId: res.songId,
            lrc: res.lrc,
            tlyric: res.tlyric,
            yrc: res.yrc,
            romalrc: res.romalrc,
            pureMusic: res.pureMusic,
            status: res.status,
          })
        })
      }
    }
  }

  async function tick() {
    if (!ws || ws.readyState !== 1) return
    if (!enabled) return
    var p = null
    try { p = await readPlayer() } catch (e) { p = null }
    if (!ws || ws.readyState !== 1 || !enabled) return
    var na = nativeAudioState()
    if (na) {
      if (p) {
        if (na.known) p.playing = na.playing
        if (na.positionMs > 0 || na.known) p.positionMs = na.positionMs
        if (na.durationMs > 0 && !p.durationMs) p.durationMs = na.durationMs
        // 靠近结尾的进度更可信：原生事件相比模型/元素更准
        if (na.durationMs > 0 && p.durationMs > 0 && Math.abs(na.durationMs - p.durationMs) > 3000 && na.positionMs > 0) {
          p.durationMs = na.durationMs
        }
      } else if (na.known) {
        p = {
          songId: '',
          title: '',
          artist: '',
          album: '',
          coverUrl: '',
          durationMs: na.durationMs,
          pureMusic: false,
          playing: na.playing,
          positionMs: na.positionMs,
          rate: 1,
        }
      }
    }
    if (!p) {
      if (Date.now() - diagAt > 15000) {
        diagAt = Date.now()
        log('暂未读到播放信息')
      }
      return
    }
    if (p.songId) sendTrackIfChanged(p)
    var now = Date.now()
    if (
      now - lastSentStateAt >= 180 ||
      !lastState ||
      lastState.playing !== p.playing ||
      !lastState.sent
    ) {
      lastSentStateAt = now
      lastState = { playing: p.playing, sent: true }
      wsSend({
        type: 'state',
        playing: !!p.playing,
        positionMs: p.positionMs,
        rate: p.rate || 1,
        durationMs: p.durationMs || 0,
        updatedAt: now,
      })
    }
  }

  /* ------------------------------------------------------------ 配置页 */

  function onConfig() {
    var styleId = 'lyricsfloat-bridge-style'
    if (!document.getElementById(styleId)) {
      var st = document.createElement('style')
      st.id = styleId
      st.textContent =
        '.lf-cfg{padding:16px 18px;color:#ddd;font-family:"Microsoft YaHei UI","Microsoft YaHei",system-ui,sans-serif;}' +
        '.lf-cfg-title{font-size:15px;font-weight:600;margin:0 0 12px;color:#fff;}' +
        '.lf-switch{display:inline-flex;align-items:center;gap:10px;cursor:pointer;user-select:none;font-size:14px;color:rgba(255,255,255,.86);}' +
        '.lf-switch input{position:absolute;opacity:0;width:0;height:0;pointer-events:none;}' +
        '.lf-switch .lf-track{position:relative;flex:none;width:40px;height:22px;border-radius:11px;background:#4d5c74;transition:background .18s ease;}' +
        '.lf-switch .lf-knob{position:absolute;top:2px;left:2px;width:18px;height:18px;border-radius:50%;background:#f4f6fb;box-shadow:0 1px 3px rgba(0,0,0,.35);transition:transform .18s ease,background .18s ease;}' +
        '.lf-switch input:checked+.lf-track{background:rgba(127,212,255,.38);}' +
        '.lf-switch input:checked+.lf-track .lf-knob{transform:translateX(18px);background:#a9d6ff;}' +
        '.lf-switch input:focus-visible+.lf-track{outline:2px solid rgba(127,212,255,.7);outline-offset:2px;}' +
        '.lf-cfg-desc{margin:10px 0 0;font-size:12px;color:#999;line-height:1.7;max-width:460px;}'
      document.head.appendChild(st)
    }
    var wrap = document.createElement('div')
    wrap.className = 'lf-cfg'
    var title = document.createElement('div')
    title.className = 'lf-cfg-title'
    title.textContent = 'LyricsFloat 网易云增强'
    var label = document.createElement('label')
    label.className = 'lf-switch'
    var cb = document.createElement('input')
    cb.type = 'checkbox'
    cb.checked = enabled
    var track = document.createElement('span')
    track.className = 'lf-track'
    var knob = document.createElement('span')
    knob.className = 'lf-knob'
    track.appendChild(knob)
    var span = document.createElement('span')
    span.textContent = '启用数据桥'
    cb.onchange = function () {
      enabled = cb.checked
      try { localStorage.setItem(STORAGE_KEY, enabled ? '1' : '0') } catch (e) {}
      lastTrack = null
      lastState = null
      lastLyricFor = ''
      sendHello()
      log('数据桥', enabled ? '已开启' : '已关闭')
    }
    label.appendChild(cb)
    label.appendChild(track)
    label.appendChild(span)
    var desc = document.createElement('p')
    desc.className = 'lf-cfg-desc'
    desc.textContent = '开启后向本机的 LyricsFloat 提供播放进度、歌曲信息、原生歌词与播放控制；关闭后不推送数据、不执行控制。插件只连接本机回环地址，不会联网上传。'
    wrap.appendChild(title)
    wrap.appendChild(label)
    wrap.appendChild(desc)
    return wrap
  }

  /* ------------------------------------------------------------ 生命周期 */

  setupNativeAudio()

  if (pluginRef && typeof pluginRef.onLoad === 'function') {
    pluginRef.onLoad(function () {
      log('loaded v' + VERSION)
      interval(function () { tick() }, 160)
      pingTimer = interval(function () {
        if (ws && ws.readyState === 1) wsSend({ type: 'ping', t: Date.now() })
      }, 1000)
      connect()
    })
  } else {
    log('未检测到 plugin 上下文，按开发模式启动 v' + VERSION)
    // 兜底：直接启动（开发/测试环境）
    interval(function () { tick() }, 160)
    pingTimer = interval(function () {
      if (ws && ws.readyState === 1) wsSend({ type: 'ping', t: Date.now() })
    }, 1000)
    connect()
  }

  if (pluginRef) {
    try { pluginRef.onConfig(onConfig) } catch (e) {}
    try {
      pluginRef.onUnload(function () {
        disposed = true
        try { if (ws) ws.close() } catch (e) {}
        timers.forEach(function (t) { clearTimeout(t); clearInterval(t) })
        try { delete window.__lyricsfloat_bridge } catch (e) {}
      })
    } catch (e) {}
  }

  window.__lyricsfloat_bridge = {
    dispose: function () {
      disposed = true
      try { if (ws) ws.close() } catch (e) {}
      timers.forEach(function (t) { clearTimeout(t); clearInterval(t) })
    },
  }
})();
