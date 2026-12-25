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

  var VERSION = '1.0.10'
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
  var liveNow = null            // 面板显示用：最近一拍读到的曲目/状态
  var lastLyricStatus = ''      // 面板显示用：最近一次原生歌词状态
  var panelTimer = null
  var panelUpdate = null

  // 原生播放器事件（audioplayer）：Load / PlayProgress / PlayState
  // state: 1 播放中，2 暂停（与客户端内置桌面歌词一致）
  var audioEv = { known: false, playing: false, posRaw: 0, durRaw: 0, at: 0 }

  var logBuf = []

  function log() {
    try {
      var args = [].slice.call(arguments).map(function (a) {
        return typeof a === 'string' ? a : (function () { try { return JSON.stringify(a) } catch (e) { return String(a) } })()
      })
      var d = new Date()
      var ts = ('0' + d.getHours()).slice(-2) + ':' + ('0' + d.getMinutes()).slice(-2) + ':' + ('0' + d.getSeconds()).slice(-2)
      logBuf.push(ts + ' ' + args.join(' '))
      if (logBuf.length > 80) logBuf.shift()
      var out = ['[LyricsFloat桥]'].concat(args)
      console.log.apply(console, out)
      if (panelUpdate) {
        try { panelUpdate() } catch (e2) {}
      }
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
      // 串行执行命令，保证快速连点时按顺序处理
      cmdChain = cmdChain.then(function () { return handleCommand(msg) }).catch(function () {})
    }
    ws.onclose = function () {
      ws = null
      if (!disposed) later(connect, 2000)
    }
    ws.onerror = function () {
      try { if (ws) ws.close() } catch (e) {}
    }
  }

  var cmdChain = Promise.resolve()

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
      legacyNativeCmder.appendRegisterCall('Load', 'audioplayer', function (playId, info) {
        if (playId) audioEv.playId = String(playId)
        if (!info) return
        var d = Number(info.duration)
        if (isFinite(d) && d > 0) audioEv.durRaw = d
      })
      legacyNativeCmder.appendRegisterCall('PlayProgress', 'audioplayer', function (playId, progress) {
        if (playId) audioEv.playId = String(playId)
        var p = Number(progress)
        if (!isFinite(p) || p < 0) return
        // 只有从没收到过 PlayState 时才用"进度在推进"推断播放中；
        // 一旦收到过 PlayState 就以它为准，避免暂停/拖动时被误判成播放中
        if (!audioEv.known && p !== audioEv.posRaw && audioEv.at && Date.now() - audioEv.at < 3000) {
          audioEv.known = true
          audioEv.playing = true
        }
        audioEv.posRaw = p
        audioEv.at = Date.now()
      })
      legacyNativeCmder.appendRegisterCall('PlayState', 'audioplayer', function (playId, __, state) {
        if (playId) audioEv.playId = String(playId)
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
  function fiberKeyOf(el) {
    if (!el) return ''
    try {
      var keys = Object.keys(el)
      for (var i = 0; i < keys.length; i++) {
        if (keys[i].indexOf('__reactInternalInstance$') === 0 || keys[i].indexOf('__reactFiber$') === 0) {
          return keys[i]
        }
      }
    } catch (e) {}
    return ''
  }

  function searchModelsFromFiber(start) {
    var top = start
    while (top && top.return) top = top.return
    var queue = [top]
    var seen = 0
    while (queue.length && seen++ < 6000) {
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
    return null
  }

  function findAppModels() {
    var sels = ['#root > *', '#app > *', '#app', '.m-player', '.m-playbar', '.m-player .prg', 'body > div']
    for (var i = 0; i < sels.length; i++) {
      try {
        var el = document.querySelector(sels[i])
        if (!el) continue
        var k = fiberKeyOf(el)
        if (!k) continue
        var ms = searchModelsFromFiber(el[k])
        if (ms) return ms
      } catch (e) {}
    }
    return null
  }

  /** BetterNCM 提供的当前歌曲（getPlayingSong/getPlaying），最省事的来源 */
  function readFromBnNcm() {
    try {
      if (typeof betterncm === 'undefined' || !betterncm.ncm) return null
      var ncm = betterncm.ncm
      var raw = null
      try { if (typeof ncm.getPlayingSong === 'function') raw = ncm.getPlayingSong() } catch (e) {}
      if (!raw || typeof raw !== 'object') {
        try { if (typeof ncm.getPlaying === 'function') raw = ncm.getPlaying() } catch (e2) {}
      }
      if (!raw || typeof raw !== 'object') return null
      var d = raw.data && typeof raw.data === 'object' ? raw.data : (raw.song && typeof raw.song === 'object' ? raw.song : raw)
      var id = d.id || d.songId || d.trackId || raw.id || ''
      var title = d.name || d.title || d.songName || raw.name || raw.title || ''
      if (!title && !id) return null
      var artist = ''
      try { artist = artistsOf(d) || artistsOf(raw) } catch (e3) {}
      if (!artist && Array.isArray(raw.artists)) {
        artist = raw.artists.map(function (a) { return a && (a.name || a) }).filter(Boolean).join(' / ')
      }
      var dur = Number(d.dt || d.duration || d.durationMs || raw.duration || 0)
      if (dur > 0 && dur < 1000) dur = dur * 1000
      var album = (d.al && d.al.name) || (d.album && d.album.name) || d.albumName || ''
      return {
        songId: String(id || ('title:' + title + '\u0001' + artist)),
        title: title,
        artist: artist,
        album: album,
        coverUrl: coverOf(d),
        durationMs: dur,
        pureMusic: false,
        playing: false,
        positionMs: 0,
        rate: 1,
      }
    } catch (e) {
      return null
    }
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

  /** DOM 兜底：从播放条元素里抓歌名/歌手/歌曲ID/时长（2.10.x 播放条） */
  function readFromDom() {
    try {
      var bar = document.querySelector('.m-playbar') || document.querySelector('.m-player')
      if (!bar) return null
      var nameEl =
        bar.querySelector('.words .name') ||
        bar.querySelector('.name') ||
        bar.querySelector('[class*="song-name"]') ||
        bar.querySelector('[class*="track-name"]') ||
        bar.querySelector('[class*="songName"]')
      var title = ''
      var id = ''
      if (nameEl) {
        title = (nameEl.getAttribute('title') || nameEl.textContent || '').trim()
        var href = nameEl.getAttribute('href') || ''
        var m = href.match(/[?&]id=(\d+)/) || href.match(/\/song\/(\d+)/)
        if (m) id = m[1]
      }
      if (!title) {
        var resEl = bar.querySelector('[data-res-id], [data-song-id], [data-id]')
        if (resEl) {
          id = resEl.getAttribute('data-res-id') || resEl.getAttribute('data-song-id') || resEl.getAttribute('data-id') || ''
        }
      }
      if (!title && !id) return null
      var byEl = bar.querySelector('.words .by') || bar.querySelector('.by')
      var artist = (byEl && byEl.textContent ? byEl.textContent : '').replace(/^\s*-\s*/, '').trim()
      var durMs = 0
      var dsc = bar.querySelector('.time .dsc') || bar.querySelector('.time em') || bar.querySelector('.time')
      if (dsc) {
        var mm = String(dsc.textContent || '').match(/(\d{1,2}):(\d{2})(?::(\d{2}))?/)
        if (mm) durMs = mm[3] ? (Number(mm[1]) * 3600 + Number(mm[2]) * 60 + Number(mm[3])) * 1000 : (Number(mm[1]) * 60 + Number(mm[2])) * 1000
      }
      var imgEl = bar.querySelector('.head img') || bar.querySelector('img')
      var cover = (imgEl && imgEl.getAttribute('src')) || ''
      if (!id && !title) return null
      return {
        songId: id || ('title:' + title + '\u0001' + artist),
        title: title,
        artist: artist,
        album: '',
        coverUrl: cover,
        durationMs: durMs,
        pureMusic: false,
        playing: false,
        positionMs: 0,
        rate: 1,
      }
    } catch (e) {
      return null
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
    // -1) BetterNCM 自带的当前歌曲接口（最可靠）
    var bp = readFromBnNcm()
    if (bp && (bp.title || /^\d+$/.test(bp.songId))) {
      if (!bp.title || !bp.artist || !bp.coverUrl || !bp.durationMs) {
        var bd = /^\d+$/.test(bp.songId) ? await fetchTrackDetail(bp.songId) : null
        if (bd) {
          bp.title = bp.title || bd.title
          bp.artist = bp.artist || bd.artist
          bp.album = bp.album || bd.album
          bp.coverUrl = bp.coverUrl || bd.coverUrl
          bp.durationMs = bp.durationMs || bd.durationMs
        }
      }
      return bp
    }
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
    // 0.5) DOM 播放条兜底（React 结构拿不到时）
    var dp = readFromDom()
    if (dp && dp.songId) {
      if (!dp.title || !dp.artist || !dp.coverUrl || !dp.durationMs) {
        var dd = /^\d+$/.test(dp.songId) ? await fetchTrackDetail(dp.songId) : null
        if (dd) {
          dp.title = dp.title || dd.title
          dp.artist = dp.artist || dd.artist
          dp.album = dp.album || dd.album
          dp.coverUrl = dp.coverUrl || dd.coverUrl
          dp.durationMs = dp.durationMs || dd.durationMs
        }
      }
      return dp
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

  /** 调原生 audioplayer 命令：channel.call(name, cb, args) */
  function nativeCmd(name, args) {
    try {
      if (typeof channel !== 'undefined' && channel && typeof channel.call === 'function') {
        channel.call(name, function () {}, args || [])
        return true
      }
    } catch (e) {}
    try {
      if (typeof legacyNativeCmder !== 'undefined' && legacyNativeCmder && typeof legacyNativeCmder.call === 'function') {
        legacyNativeCmder.call(name, args || [], function () {})
        return true
      }
    } catch (e2) {}
    return false
  }

  /** 2.10.x 主窗口播放条按钮（app.html 模板：.m-player .btnc-prv / .btnp / .btnc-nxt） */
  function playerBar() {
    var bars = document.querySelectorAll('.m-player')
    for (var i = 0; i < bars.length; i++) {
      if (!/(^|\s)f-dn(\s|$)/.test(bars[i].className || '')) return bars[i]
    }
    return bars.length ? bars[0] : null
  }

  function clickBar(sel) {
    try {
      var bar = playerBar()
      var el = bar && bar.querySelector(sel)
      if (!el) return false
      el.click()
      return true
    } catch (e) {
      return false
    }
  }

  /** 播放条上的播放/暂停按钮 */
  function playButton() {
    var bar = playerBar()
    return bar ? bar.querySelector('.btnp') : null
  }

  /**
   * 网易云自己的 UI 状态：按钮上有 btnp-pause 表示正在播放（点击会暂停），
   * btnp-play 表示已暂停（点击会播放）。客户端内部状态以这个为准，
   * 原生的 audioplayer 事件只作辅助，不能用它反推客户端 UI 状态。
   */
  function uiPlaying() {
    var b = playButton()
    if (!b) return null
    var cls = ' ' + String(b.className || '') + ' '
    if (cls.indexOf(' btnp-pause ') >= 0) return true
    if (cls.indexOf(' btnp-play ') >= 0) return false
    return null
  }

  function isPlayingNow() {
    var u = uiPlaying()
    if (u !== null) return u
    if (audioEv.known) return audioEv.playing
    if (liveNow) return !!liveNow.playing
    return false
  }

  async function waitUiPlaying(want, timeoutMs) {
    var deadline = Date.now() + timeoutMs
    while (Date.now() < deadline) {
      if (disposed || !enabled) return false
      var u = uiPlaying()
      if (u === want) return true
      // 按钮没有状态类时（客户端改版）退回原生 PlayState
      if (u === null && audioEv.known && audioEv.playing === want) return true
      await sleep(40)
    }
    var u2 = uiPlaying()
    if (u2 !== null) return u2 === want
    return audioEv.known && audioEv.playing === want
  }

  function sleep(ms) {
    return new Promise(function (resolve) {
      var t = setTimeout(resolve, ms)
      timers.push(t)
    })
  }

  /** 等原生 PlayState 到达目标状态；超时返回 false */
  async function waitPlaying(want, timeoutMs) {
    var deadline = Date.now() + timeoutMs
    while (Date.now() < deadline) {
      if (disposed || !enabled) return false
      if (audioEv.known && audioEv.playing === want) return true
      await sleep(45)
    }
    return audioEv.known && audioEv.playing === want
  }

  async function doControl(kind, positionMs) {
    var playId = audioEv.playId || ''
    if (kind === 'play' || kind === 'pause' || kind === 'toggle') {
      var want = kind === 'toggle' ? !isPlayingNow() : kind === 'play'
      // 只走网易云自己的播放条按钮：客户端自己切状态、自己同步 UI 与缓冲。
      // 不用原生 audioplayer.play/pause —— 那会绕过客户端状态机，界面按钮不变、
      // 切歌后时钟在走却没声音，甚至把客户端的播放控制搞坏（只能重启网易云）。
      if (!playButton()) {
        log('控制', kind, '失败：找不到播放条按钮，交回 SMTC')
        return false
      }
      for (var attempt = 0; attempt < 2; attempt++) {
        var cur = uiPlaying()
        if (cur === null) cur = audioEv.known ? audioEv.playing : null
        if (cur === want) {
          log('控制', kind, attempt === 0 ? '已处于目标状态' : '重试前已到位')
          return true
        }
        if (!clickBar('.btnp')) break
        if (await waitUiPlaying(want, attempt === 0 ? 900 : 600)) {
          log('控制', kind, attempt === 0 ? '→按钮确认' : '→按钮重试确认')
          return true
        }
        // 按钮状态不明且原生也没变化时不要盲点第二次，避免 toggle 反切
        if (uiPlaying() === null && !audioEv.known) break
      }
      log('控制', kind, '失败：播放按钮未切换（ui=' + uiPlaying() + ' now=' + audioEv.playing + '），交回 SMTC')
      return false
    }
    if (kind === 'next') {
      if (clickBar('.btnc-nxt')) {
        log('控制 next →点击下一首')
        return true
      }
      log('控制 next 失败：找不到下一首按钮')
      return false
    }
    if (kind === 'prev') {
      if (clickBar('.btnc-prv')) {
        log('控制 prev →点击上一首')
        return true
      }
      log('控制 prev 失败：找不到上一首按钮')
      return false
    }
    if (kind === 'seek') {
      var ms = Math.max(0, Number(positionMs) || 0)
      var sec = ms / 1000
      var seekId = 'lf-s-' + Date.now()
      if (nativeCmd('audioplayer.seek', [playId, seekId, sec])) {
        log('控制 seek →原生', sec.toFixed(1) + 's')
        return true
      }
      // 兜底：直接点进度条对应位置
      var prg = (function () {
        var bar = playerBar()
        return bar && bar.querySelector('.prg')
      })()
      if (!prg) {
        log('控制 seek 失败：找不到进度条')
        return false
      }
      var dur = (liveNow && liveNow.durationMs) || (nativeAudioState() && nativeAudioState().durationMs) || 0
      if (!(dur > 0)) {
        log('控制 seek 失败：未知时长')
        return false
      }
      var rect = prg.getBoundingClientRect()
      if (!rect.width) return false
      var x = rect.left + rect.width * Math.min(1, Math.max(0, ms / dur))
      var y = rect.top + rect.height / 2
      var opts = { bubbles: true, cancelable: true, clientX: x, clientY: y, button: 0, buttons: 1, pointerId: 1, pointerType: 'mouse' }
      try { prg.dispatchEvent(new PointerEvent('pointerdown', opts)) } catch (e) {}
      try { prg.dispatchEvent(new MouseEvent('mousedown', opts)) } catch (e2) {}
      try { prg.dispatchEvent(new MouseEvent('mouseup', opts)) } catch (e3) {}
      try { prg.dispatchEvent(new PointerEvent('pointerup', opts)) } catch (e4) {}
      log('控制 seek →进度条点击', sec.toFixed(1) + 's')
      return true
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
          lastLyricStatus =
            res.status === 'ready'
              ? '原生歌词：已就绪'
              : res.status === 'pure'
                ? '纯音乐，无歌词'
                : res.status === 'fail'
                  ? '原生歌词获取失败（将回落在线源）'
                  : res.status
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
      writeDiag(false)
      return
    }
    liveNow = {
      title: p.title || '',
      artist: p.artist || '',
      songId: p.songId || '',
      playing: !!p.playing,
      positionMs: p.positionMs || 0,
      durationMs: p.durationMs || 0,
    }
    if (panelUpdate) {
      try { panelUpdate() } catch (e) {}
    }
    if (p.songId) sendTrackIfChanged(p)
    writeDiag(false)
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

  function fmtTime(ms) {
    var t = Math.max(0, Math.floor((Number(ms) || 0) / 1000))
    var m = Math.floor(t / 60)
    var sec = t % 60
    return m + ':' + ('0' + sec).slice(-2)
  }

  function bridgeConnected() {
    return !!(ws && ws.readyState === 1)
  }

  function onConfig() {
    if (panelTimer) {
      clearInterval(panelTimer)
      panelTimer = null
    }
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
        '.lf-cfg-desc{margin:10px 0 0;font-size:12px;color:#999;line-height:1.7;max-width:460px;}' +
        '.lf-panel{margin-top:18px;padding-top:14px;border-top:1px solid rgba(255,255,255,.09);}' +
        '.lf-panel-title{font-size:13px;font-weight:600;color:rgba(255,255,255,.9);margin:0 0 8px;}' +
        '.lf-kv{display:flex;gap:10px;font-size:12px;line-height:1.9;color:rgba(255,255,255,.8);}' +
        '.lf-kv .k{flex:none;width:64px;color:rgba(255,255,255,.42);}' +
        '.lf-kv .v{min-width:0;word-break:break-all;}' +
        '.lf-dot{display:inline-block;width:8px;height:8px;border-radius:50%;margin-right:6px;vertical-align:1px;background:#777;}' +
        '.lf-dot.on{background:#7ee787;}.lf-dot.off{background:#f0883e;}' +
        '.lf-logs{margin:8px 0 0;padding:8px 10px;max-height:180px;overflow:auto;border-radius:7px;background:rgba(0,0,0,.32);' +
        'border:1px solid rgba(255,255,255,.07);font:11px/1.65 Consolas,"Cascadia Mono",monospace;color:rgba(255,255,255,.72);white-space:pre-wrap;word-break:break-all;}' +
        '.lf-logs:empty::before{content:"暂无日志";color:rgba(255,255,255,.35);}'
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
      if (panelUpdate) panelUpdate()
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

    // 状态与日志面板
    var panel = document.createElement('div')
    panel.className = 'lf-panel'
    var pTitle = document.createElement('div')
    pTitle.className = 'lf-panel-title'
    pTitle.textContent = '运行状态与日志'
    panel.appendChild(pTitle)
    function kv(k, key) {
      var row = document.createElement('div')
      row.className = 'lf-kv'
      var kk = document.createElement('span')
      kk.className = 'k'
      kk.textContent = k
      var vv = document.createElement('span')
      vv.className = 'v'
      vv.setAttribute('data-lf-kv', key)
      row.appendChild(kk)
      row.appendChild(vv)
      panel.appendChild(row)
      return vv
    }
    kv('桥连接', 'conn')
    kv('播放状态', 'state')
    kv('当前曲目', 'track')
    kv('歌词来源', 'lyric')
    var logPre = document.createElement('pre')
    logPre.className = 'lf-logs'
    logPre.setAttribute('data-lf-logs', '1')
    panel.appendChild(logPre)
    wrap.appendChild(panel)

    // BetterNCM 的配置页可能把返回的 DOM 重新挂到它自己的容器（甚至复制一份），
    // 所以每拍都按 data 属性在文档里现找节点，不依赖创建时的引用
    panelUpdate = function () {
      var nodes = document.querySelectorAll('[data-lf-kv]')
      for (var i = 0; i < nodes.length; i++) {
        var el = nodes[i]
        var key = el.getAttribute('data-lf-kv')
        if (key === 'conn') {
          var on = bridgeConnected()
          el.innerHTML = ''
          var dot = document.createElement('span')
          dot.className = 'lf-dot ' + (on ? 'on' : 'off')
          el.appendChild(dot)
          el.appendChild(document.createTextNode(on ? '已连接 LyricsFloat' : '未连接（请打开 LyricsFloat）'))
        } else if (key === 'state') {
          if (!enabled) el.textContent = '数据桥已关闭'
          else if (liveNow) {
            el.textContent =
              (liveNow.playing ? '播放中' : '未播放（暂停）') +
              (liveNow.durationMs > 0
                ? ' · ' + fmtTime(liveNow.positionMs) + ' / ' + fmtTime(liveNow.durationMs)
                : '')
          } else el.textContent = '暂无数据'
        } else if (key === 'track') {
          el.textContent =
            liveNow && liveNow.title
              ? liveNow.title + (liveNow.artist ? ' - ' + liveNow.artist : '') + (liveNow.songId ? '（' + liveNow.songId + '）' : '')
              : '未读到'
        } else if (key === 'lyric') {
          el.textContent = lastLyricStatus || '—'
        }
      }
      var logs = document.querySelectorAll('[data-lf-logs]')
      var text = logBuf.slice(-40).join('\n')
      for (var j = 0; j < logs.length; j++) {
        var pre = logs[j]
        if (pre.textContent !== text) {
          pre.textContent = text
          try { pre.scrollTop = pre.scrollHeight } catch (e) {}
        }
      }
    }
    panelUpdate()
    // 不因为节点不在文档里就停掉：BetterNCM 可能换了容器/复制了节点，现找即可
    panelTimer = setInterval(function () {
      if (panelUpdate) panelUpdate()
    }, 600)
    return wrap
  }

  /* ------------------------------------------------------------ 诊断（写本机文件，仅在连接/排查时用） */

  var diagWriteAt = 0
  var diagWriting = false

  function safeCall(fn) {
    try { return fn() } catch (e) { return 'ERR:' + ((e && e.message) || e) }
  }

  function collectDiag() {
    var out = {
      v: VERSION,
      ts: Date.now(),
      ws: !!(ws && ws.readyState === 1),
      enabled: enabled,
      audioEv: safeCall(function () { return Object.assign({}, audioEv) }),
      legacy: safeCall(function () { return typeof legacyNativeCmder !== 'undefined' && !!legacyNativeCmder }),
      bn: safeCall(function () { return typeof betterncm !== 'undefined' && !!betterncm }),
      title: safeCall(function () { return document.title }),
      root: safeCall(function () {
        var el = document.querySelector('#root > *')
        if (!el) return null
        return Object.keys(el).map(function (k) { return k.slice(0, 34) })
      }),
      models: safeCall(function () {
        var ms = findAppModels()
        if (!ms) return null
        return ms.map(function (m) {
          return {
            ns: m && m.namespace,
            stateKeys: m && m.state ? Object.keys(m.state).slice(0, 60) : null,
          }
        })
      }),
      playingState: safeCall(function () {
        var ms = findAppModels()
        if (!ms) return null
        for (var i = 0; i < ms.length; i++) {
          var m = ms[i]
          if (!m || m.namespace !== 'playing' || !m.state) continue
          var s = m.state
          var pick = {}
          var names = ['playing', 'playedTime', 'resourceTrackId', 'resourceName', 'resourceArtist', 'resourceDuration', 'position', 'currentTime', 'playState', 'playingState', 'trackId', 'songId']
          for (var j = 0; j < names.length; j++) {
            if (typeof s[names[j]] !== 'undefined') pick[names[j]] = s[names[j]]
          }
          return pick
        }
        return null
      }),
      store: safeCall(function () {
        var st = storeState()
        if (!st) return null
        return Object.keys(st).slice(0, 50)
      }),
      audio: safeCall(function () {
        var a = document.querySelector('audio')
        if (!a) return null
        return { paused: a.paused, currentTime: a.currentTime, duration: a.duration, readyState: a.readyState }
      }),
      fromModels: safeCall(function () {
        var r = readFromModels()
        return r ? { id: r.songId, title: r.title, artist: r.artist, dur: r.durationMs, play: r.playing, pos: r.positionMs } : null
      }),
      nativeState: safeCall(function () { return nativeAudioState() }),
      player: safeCall(function () {
        var el = document.querySelector('.m-player') || document.querySelector('.m-player-fm')
        var has = document.querySelector('.prg .has')
        return { playerEl: !!el, prgHas: has ? has.style.transform || has.style.width || '' : null }
      }),
      domProbe: safeCall(function () {
        var sels = ['#root > *', '#root', '#app > *', '#app', '.m-playbar', '.m-player', '.m-player .prg', 'body > div']
        var hits = {}
        for (var i = 0; i < sels.length; i++) {
          var el = document.querySelector(sels[i])
          hits[sels[i]] = el ? { cls: String(el.className || '').slice(0, 60), fiber: !!fiberKeyOf(el) } : null
        }
        var bar = document.querySelector('.m-playbar') || document.querySelector('.m-player')
        var txt = ''
        try { txt = bar ? String(bar.innerText || '').replace(/\s+/g, ' ').slice(0, 200) : '' } catch (e) {}
        var names = []
        try {
          var nodes = document.querySelectorAll('[class*="name"], [class*="song"], [class*="title"], [class*="track"]')
          for (var j = 0; j < nodes.length && j < 16; j++) {
            var n = nodes[j]
            names.push(n.tagName + '.' + String(n.className || '').slice(0, 40) + '|' + String(n.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 30))
          }
        } catch (e) {}
        return { hits: hits, barText: txt, nameNodes: names }
      }),
      domTrack: safeCall(function () {
        var r = readFromDom()
        return r ? { id: r.songId, title: r.title, artist: r.artist, dur: r.durationMs } : null
      }),
      bnSong: safeCall(function () {
        if (typeof betterncm === 'undefined' || !betterncm.ncm) return null
        var out = {}
        try { if (typeof betterncm.ncm.getPlayingSong === 'function') out.song = betterncm.ncm.getPlayingSong() } catch (e) { out.songErr = String(e) }
        try { if (typeof betterncm.ncm.getPlaying === 'function') out.playing = betterncm.ncm.getPlaying() } catch (e2) { out.playingErr = String(e2) }
        var t = ''
        try { t = JSON.stringify(out) } catch (e3) { t = String(out) }
        return t.slice(0, 1800)
      }),
      ncmApi: safeCall(function () {
        return typeof betterncm !== 'undefined' && betterncm.ncm ? Object.keys(betterncm.ncm) : null
      }),
      winKeys: safeCall(function () {
        return Object.keys(window).filter(function (k) {
          return /webpack|store|play|app|model|redux|dva|react/i.test(k)
        }).slice(0, 60)
      }),
    }
    return out
  }

  function writeDiag(force) {
    if (!force && Date.now() - diagWriteAt < 10000) return
    if (diagWriting) return
    diagWriteAt = Date.now()
    var text = ''
    try { text = JSON.stringify(collectDiag(), null, 1) } catch (e) { return }
    var path = 'C:/betterncm/lyricsfloat-diag.json'
    diagWriting = true
    try {
      if (typeof betterncm !== 'undefined' && betterncm.fs && betterncm.fs.writeFile) {
        Promise.resolve(betterncm.fs.writeFile(path, new Blob([text], { type: 'application/json' })))
          .catch(function () {})
          .then(function () { diagWriting = false })
        return
      }
    } catch (e) {}
    try {
      if (typeof betterncm_native !== 'undefined' && betterncm_native.fs && betterncm_native.fs.writeFileText) {
        betterncm_native.fs.writeFileText(path, text)
      }
    } catch (e) {}
    diagWriting = false
  }

  /* ------------------------------------------------------------ 生命周期 */

  setupNativeAudio()

  if (pluginRef && typeof pluginRef.onLoad === 'function') {
    pluginRef.onLoad(function () {
      log('loaded v' + VERSION)
      later(function () { writeDiag(true) }, 1500)
      interval(function () { tick() }, 160)
      pingTimer = interval(function () {
        if (ws && ws.readyState === 1) wsSend({ type: 'ping', t: Date.now() })
      }, 1000)
      connect()
    })
  } else {
    log('未检测到 plugin 上下文，按开发模式启动 v' + VERSION)
    later(function () { writeDiag(true) }, 1500)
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
        if (panelTimer) { clearInterval(panelTimer); panelTimer = null }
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
