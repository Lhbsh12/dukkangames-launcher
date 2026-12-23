import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import './theme.css'
import './shell.css'
import './dukkan.css'
import './styles/vice-overhaul.css'
import logoUrl from './assets/logo.png'
import themeHypeUrl from './assets/theme-hype.mp3'
import { applyDir, getLang, setLang, tText } from './i18n'
import { applyThemeToDocument } from './palette'
import { mountModsView, type ModsViewController } from './mods'
import { mountControlsView } from './views/controls'
import { mountGraphicsView } from './views/graphics'
import { mountPlayView } from './views/play'
import { mountQuickPlayView } from './views/quickplay'
import { mountSystemView } from './views/system'
import { mountFirstUpdatePrefsSheet, mountWizardView, type UpgraderPrefsSummaryLike } from './views/wizard'
import { bindUpdateButtons, renderUpdateButtonHtml } from './update-ui'
import { disposeSharedLaunchPipeline, getSharedLaunchPipeline } from './launch-pipeline'
import type {
  AppMode,
  Config,
  Definition,
  LaunchModeInfo,
  LaunchOptions,
  Paths,
  ProcessStateDto,
  ProcessStatus,
  ShellViewContext,
  ShellViewId,
} from './types'

const APP_VERSION = '3.1.0'
const LANG_STORAGE_KEY = 'dukkan.lang'

interface NavEntry {
  id: ShellViewId
  labelEn: string
  labelAr: string
  icon: string
}

const NAV_ITEMS: NavEntry[] = [
  {
    id: 'play',
    labelEn: 'Play',
    labelAr: 'العب',
    icon: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="6 4 20 12 6 20 6 4"/></svg>`,
  },
  {
    id: 'graphics',
    labelEn: 'Graphics',
    labelAr: 'الرسوميات',
    icon: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="13" rx="2"/><path d="M8 21h8M12 17v4"/></svg>`,
  },
  {
    id: 'controls',
    labelEn: 'Controls',
    labelAr: 'التحكم',
    icon: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6.5 9.5h11a4 4 0 0 1 3.8 5.2l-.7 2.4a2.2 2.2 0 0 1-3.7.8L15 16H9l-1.9 1.9a2.2 2.2 0 0 1-3.7-.8l-.7-2.4A4 4 0 0 1 6.5 9.5Z"/><path d="M8 12.7h2M9 11.7v2M15.3 12.3h.01M16.7 13.7h.01"/></svg>`,
  },
  {
    id: 'mods',
    labelEn: 'Mods',
    labelAr: 'المودات',
    icon: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 2l8 4.5v11L12 22l-8-4.5v-11L12 2z"/><path d="M12 12l8-4.5M12 12v10M12 12L4 7.5"/></svg>`,
  },
  {
    id: 'system',
    labelEn: 'System & Saves',
    labelAr: 'النظام والحفظ',
    icon: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 3a9 9 0 1 0 9 9"/><path d="M12 7v5l3 2"/><path d="M19 3v4h4"/></svg>`,
  },
]

const defaultPaths: Paths = {
  gameDir: '',
  larpExe: '',
  dataDir: '',
  cacheDir: '',
  bindings: '',
  shaderReplace: '',
  modsDir: '',
}

const defaultLaunch: LaunchOptions = {
  console: 'series-s',
  resolution: '1920x1080',
  skipIntro: true,
  streamBudget: null,
  cardBudget: null,
  ultimateEdition: false,
  viceCityPack: false,
  dlssPreset: 'default',
  dlssInt8: 'off',
  rt: 'hardware',
  mipBias: null,
  subrenderWorkers: 0,
  lazyPipelines: false,
  perfOverlay: 'mini',
  panelCorner: 'top-left',
  ultrawide: false,
  allowTearing: true,
  vsync: false,
  asyncCompute: true,
  weatherFix: false,
  dsTriggers: true,
  dsTriggerStrength: 'strong',
  dsLightbar: 'dynamic',
  dsHaptics: true,
  dstorageCacheGb: null,
  useMfgUnlocker: false,
  mfgUnlocker: '',
  keptMipsMb: null,
  prepareMode: 'full',
  hidePipelineBanner: false,
  autoMinimize: true,
  gameLanguage: 'auto',
  rainFix: true,
  gpuCrashDiagnostics: false,
  dsInput: 'auto',
  shaderReplaceMode: 'auto',
  cpuCoresPolicy: 'fast',
  nvapiCvv: false,
  memoryMode: 'auto',
  frameGenerator: 'auto',
  dualsenseSpeaker: false,
  overlayLegacy: false,
  inputMode: 'mnk',
}

const state: {
  appMode: AppMode
  activeView: ShellViewId
  config: Config
  definitions: Definition[]
  maximized: boolean
  running: boolean
  launchModeInfo: LaunchModeInfo | null
  globalNotice: string
  globalNoticeKind: 'info' | 'ok' | 'danger'
} = {
  appMode: 'full',
  activeView: 'play',
  config: {
    paths: defaultPaths,
    launch: defaultLaunch,
    theme: { preset: 'dukkan', colors: {} },
    simpleMode: true,
    autoTuneMode: 'low_spec_8gb',
    autoTunedSignature: '',
    arabicMode: 'off',
    arabicFont: 'ibm_plex',
    onboardingCompleted: true,
    hardwareTier: 'low_spec_8gb',
  },
  definitions: [],
  maximized: false,
  running: false,
  launchModeInfo: null,
  globalNotice: '',
  globalNoticeKind: 'info',
}

let activeViewCleanup: (() => void) | null = null
let activeModsController: ModsViewController | null = null
let prefsSheetCleanup: (() => void) | null = null
let prefsSheetChecked = false
let unlistenModeSwitch: UnlistenFn | null = null
let unlistenProcessStatus: UnlistenFn | null = null
let shaderPrepRunning = false
let activeProcessKind: string | null = null
let modeSwitchInFlight = false
let focusSyncTimer: number | null = null
const processSubscribers = new Set<(running: boolean, kind: string | null) => void>()

const GUIDE_URL = 'https://dukkangames.com/launcher-guide'
const ICON_AUDIO_ON = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>`
const ICON_AUDIO_OFF = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="23" y1="9" x2="17" y2="15"/><line x1="17" y1="9" x2="23" y2="15"/></svg>`

let audioMuted = false
let hypeAudio: HTMLAudioElement | undefined
let hypeFadeTimer: number | undefined
let hypeInteractionBound = false
const HYPE_TARGET_VOL = 0.24

function openLauncherGuide(): void {
  void invoke('open_link', { name: 'guide' })
    .catch(() => invoke('open_link', { name: 'dukkan-support' }))
    .catch(() => invoke('open_external_url', { url: GUIDE_URL }))
    .catch(() => undefined)
}

function updateAudioButtonUi(): void {
  document.documentElement.dataset.audioMuted = String(audioMuted)
  const isAr = getLang() === 'ar'
  const label = audioMuted
    ? (isAr ? 'تشغيل موسيقى المشغّل' : 'Unmute launcher music')
    : (isAr ? 'كتم موسيقى المشغّل' : 'Mute launcher music')
  document.querySelectorAll<HTMLButtonElement>('#btnAudioToggle').forEach((btn) => {
    btn.classList.toggle('is-muted', audioMuted)
    btn.setAttribute('aria-pressed', String(audioMuted))
    btn.title = label
    btn.setAttribute('aria-label', label)
    const onIco = btn.querySelector<HTMLElement>('[data-audio-on]')
    const offIco = btn.querySelector<HTMLElement>('[data-audio-off]')
    if (onIco) onIco.hidden = audioMuted
    if (offIco) offIco.hidden = !audioMuted
  })
}

function fadeStopHypeAudio(durationMs = 260): void {
  if (hypeFadeTimer !== undefined) {
    window.clearInterval(hypeFadeTimer)
    hypeFadeTimer = undefined
  }
  const audio = hypeAudio
  if (!audio || audio.paused) return
  if (durationMs <= 0 || audio.volume <= 0.01) {
    audio.pause()
    audio.currentTime = 0
    return
  }
  const startVol = audio.volume
  const steps = 10
  let step = 0
  hypeFadeTimer = window.setInterval(() => {
    step += 1
    if (!hypeAudio || step >= steps) {
      if (hypeFadeTimer !== undefined) {
        window.clearInterval(hypeFadeTimer)
        hypeFadeTimer = undefined
      }
      if (hypeAudio) {
        hypeAudio.pause()
        hypeAudio.currentTime = 0
      }
      return
    }
    hypeAudio.volume = Math.max(0, startVol * (1 - step / steps))
  }, Math.max(20, Math.round(durationMs / steps)))
}

function startHypeAudioLoop(): void {
  if (audioMuted || (state.running && activeProcessKind === 'play')) return
  if (!hypeAudio) {
    hypeAudio = new Audio(themeHypeUrl)
    hypeAudio.preload = 'auto'
    hypeAudio.loop = true
  }
  if (!hypeAudio.paused) return
  const fadeUp = () => {
    if (hypeFadeTimer !== undefined) {
      window.clearInterval(hypeFadeTimer)
      hypeFadeTimer = undefined
    }
    let step = 0
    hypeFadeTimer = window.setInterval(() => {
      step += 1
      if (!hypeAudio || audioMuted || hypeAudio.paused) {
        if (hypeFadeTimer !== undefined) {
          window.clearInterval(hypeFadeTimer)
          hypeFadeTimer = undefined
        }
        return
      }
      hypeAudio.volume = Math.min(HYPE_TARGET_VOL, (HYPE_TARGET_VOL * step) / 10)
      if (step >= 10) {
        if (hypeFadeTimer !== undefined) {
          window.clearInterval(hypeFadeTimer)
          hypeFadeTimer = undefined
        }
      }
    }, 55)
  }
  hypeAudio.volume = 0
  void hypeAudio
    .play()
    .then(() => {
      fadeUp()
    })
    .catch(() => {
      if (hypeInteractionBound) return
      hypeInteractionBound = true
      const resumeOnInput = () => {
        hypeInteractionBound = false
        window.removeEventListener('pointerdown', resumeOnInput, true)
        window.removeEventListener('keydown', resumeOnInput, true)
        if (!audioMuted && !(state.running && activeProcessKind === 'play') && hypeAudio && hypeAudio.paused) {
          hypeAudio.volume = 0
          void hypeAudio.play().then(() => fadeUp()).catch(() => undefined)
        }
      }
      window.addEventListener('pointerdown', resumeOnInput, true)
      window.addEventListener('keydown', resumeOnInput, true)
    })
}

async function toggleAudioMuted(): Promise<void> {
  const next = !audioMuted
  audioMuted = next
  updateAudioButtonUi()
  window.dispatchEvent(new CustomEvent('dukkan:audio-changed', { detail: { muted: next } }))
  if (next) {
    fadeStopHypeAudio(240)
  } else {
    startHypeAudioLoop()
  }
  try {
    const saved = await invoke<boolean>('set_audio_muted', { muted: next })
    if (typeof saved === 'boolean' && saved !== audioMuted) {
      audioMuted = saved
      updateAudioButtonUi()
    }
  } catch {
    // Browser preview fallback keeps in-memory mute toggle.
  }
}

let appliedViewportZoom = 1
let zoomSyncInFlight = false
let zoomSyncPending = false

async function syncViewportScale(): Promise<void> {
  if (zoomSyncInFlight) {
    zoomSyncPending = true
    return
  }
  const vw = window.innerWidth
  const vh = window.innerHeight
  if (!vw || !vh) return
  const designW = state.appMode === 'quick-play' ? 780 : 1024
  const designH = state.appMode === 'quick-play' ? 500 : 660
  const baseW = vw * appliedViewportZoom
  const baseH = vh * appliedViewportZoom
  const rawScale = Math.min(1, baseW / designW, baseH / designH)
  const target =
    baseW >= designW - 2 && baseH >= designH - 2
      ? 1
      : Math.max(0.55, Math.min(1, Math.floor(rawScale * 1000) / 1000))
  if (Math.abs(target - appliedViewportZoom) < 0.005) return

  const prev = appliedViewportZoom
  appliedViewportZoom = target
  zoomSyncInFlight = true
  try {
    await invoke('set_webview_zoom', { factor: target })
    document.documentElement.style.zoom = ''
  } catch {
    appliedViewportZoom = prev
    document.documentElement.style.zoom = target === 1 ? '' : String(target)
    appliedViewportZoom = target
  } finally {
    zoomSyncInFlight = false
    if (zoomSyncPending) {
      zoomSyncPending = false
      window.requestAnimationFrame(() => void syncViewportScale())
    }
  }
}

function prefersReducedMotion(): boolean {
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches
  } catch {
    return false
  }
}

function updateFooterProcessStatus(): void {
  const dot = document.getElementById('footerStatusDot')
  const text = document.getElementById('footerStatusText')
  dot?.classList.toggle('is-running', state.running)
  if (text) {
    const isAr = getLang() === 'ar'
    text.textContent = state.running
      ? isAr ? 'اللعبة قيد التشغيل الآن' : 'Grand Theft Auto VI is running'
      : isAr ? 'جاهز للعب' : 'Ready to play'
  }
}

function notifyProcessSubscribers(): void {
  for (const listener of processSubscribers) {
    try {
      listener(state.running, activeProcessKind)
    } catch {
      // Ignore subscriber errors so all listeners are notified.
    }
  }
}

function applyProcessState(running: boolean, kind: string | null, forceNotify = false): boolean {
  const nextKind = running ? kind : null
  const changed = state.running !== running || activeProcessKind !== nextKind
  state.running = running
  activeProcessKind = nextKind
  if (!running) {
    shaderPrepRunning = false
  }
  updateFooterProcessStatus()
  if (changed || forceNotify) {
    notifyProcessSubscribers()
  }
  return changed
}

function onProcessChange(listener: (running: boolean, kind: string | null) => void): () => void {
  processSubscribers.add(listener)
  return () => {
    processSubscribers.delete(listener)
  }
}

async function syncProcessState(): Promise<ProcessStateDto> {
  try {
    const res = await invoke<ProcessStateDto>('get_process_state')
    const active = Boolean(res?.active)
    const kind = active ? (res?.kind ?? null) : null
    if (!active) {
      shaderPrepRunning = false
    } else if (kind === 'shaders') {
      shaderPrepRunning = true
    }
    const changed = applyProcessState(active, kind)
    return { active, kind }
  } catch {
    return { active: state.running, kind: activeProcessKind }
  }
}

  const esc = (text: string): string =>
  text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;')

const bdi = (value: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(value)}</bdi>`

function cleanupMounted(): void {
  if (activeViewCleanup) {
    try {
      activeViewCleanup()
    } catch {
      // Ignore view teardown errors.
    }
    activeViewCleanup = null
  }
  if (activeModsController) {
    try {
      activeModsController.unmount()
    } catch {
      // Ignore mods teardown errors.
    }
    activeModsController = null
  }
}

function formatLaunchError(raw: string): string {
  const isAr = getLang() === 'ar'
  if (raw.includes('ACTIVATION_PC_MISMATCH')) {
    return isAr
      ? 'رمز التفعيل مرتبط بجهاز آخر. تواصل مع واتساب لإعادة الربط.'
      : 'This activation code is linked to another PC. Contact WhatsApp support to reset it.'
  }
  if (raw.includes('ACTIVATION_REQUIRED')) {
    return isAr
      ? 'يرجى إدخال رمز التفعيل أولاً من معالج الإعداد.'
      : 'Please enter your activation code first inside Setup.'
  }
  if (raw.includes('SHADER_PREP_REQUIRED')) {
    return isAr
      ? 'يلزم تجهيز المظللات مرة واحدة قبل التشغيل الأول.'
      : 'First-time shader preparation is needed before playing.'
  }
  if (raw.includes('LAUNCHER_BUSY') || raw.includes('An operation is already running')) {
    return isAr
      ? 'توجد عملية تشغيل أو تجهيز مظللات قيد العمل حالياً. انتظر قليلاً ثم أعد المحاولة.'
      : 'Another operation (such as shader preparation) is already running. Please wait a moment and try again.'
  }
  return raw
}

function patchGlobalNotice(): void {
  const slot = document.getElementById('globalNoticeSlot')
  if (!slot) return
  if (!state.globalNotice) {
    slot.innerHTML = ''
    return
  }
  const cls =
    state.globalNoticeKind === 'ok'
      ? 'is-ok'
      : state.globalNoticeKind === 'danger'
        ? 'is-danger'
        : 'is-info'
  slot.innerHTML = `<div class="vc-banner ${cls}" role="status">${esc(state.globalNotice)}</div>`
}

function buildContext(): ShellViewContext {
  return {
    get config() {
      return state.config
    },
    get definitions() {
      return state.definitions
    },
    setConfig: (next: Config) => {
      state.config = next
    },
    saveConfig: async () => {
      const saved = await invoke<Config | null>('save_config', { config: state.config })
      if (saved && saved.paths) {
        state.config = saved
      }
    },
    refreshLang: () => {
      applyDir(getLang())
      renderApp()
    },
    switchView: (view: ShellViewId) => {
      if (shaderPrepRunning) {
        state.globalNoticeKind = 'info'
        state.globalNotice =
          getLang() === 'ar'
            ? 'انتظر حتى يكتمل تجهيز المظللات قبل تغيير القسم.'
            : 'Please wait for shader preparation to finish before switching tabs.'
        const slot = document.getElementById('globalNoticeSlot')
        if (slot) slot.innerHTML = `<div class="vc-banner is-info" role="status">${esc(state.globalNotice)}</div>`
        return
      }
      state.activeView = view
      state.globalNotice = ''
      if (state.appMode === 'full') {
        renderActiveFullView()
      } else {
        void switchAppMode('full')
      }
    },
    switchAppMode,
    isRunning: () => state.running,
    setRunning: (val: boolean) => {
      applyProcessState(val, val ? (activeProcessKind ?? 'play') : null)
    },
    get activeProcessKind() {
      return activeProcessKind
    },
    onProcessChange,
    syncProcessState,
    launchGame: async () => {
      state.globalNotice = ''
      fadeStopHypeAudio(420)
      try {
        await invoke('start_process', { config: state.config, kind: 'play', changes: {} })
        applyProcessState(true, 'play')
        state.globalNoticeKind = 'ok'
        state.globalNotice = getLang() === 'ar' ? 'جارٍ تشغيل Grand Theft Auto VI…' : 'Launching Grand Theft Auto VI…'
      } catch (err) {
        applyProcessState(false, null)
        const raw = String(err)
        const friendly = formatLaunchError(raw)
        state.globalNoticeKind = 'danger'
        state.globalNotice = friendly
        if (state.appMode === 'full') patchGlobalNotice()
        throw new Error(friendly)
      }
      if (state.appMode === 'full') patchGlobalNotice()
    },
    stopGame: async () => {
      await invoke('stop_process')
      applyProcessState(false, null)
      state.globalNoticeKind = 'info'
      state.globalNotice = getLang() === 'ar' ? 'تم إيقاف اللعبة.' : 'Game stopped.'
      if (state.appMode === 'full') patchGlobalNotice()
    },
    get launchModeInfo() {
      return state.launchModeInfo
    },
  }
}

async function switchAppMode(mode: AppMode): Promise<void> {
  if (modeSwitchInFlight) return
  if (shaderPrepRunning && mode !== state.appMode) {
    state.globalNoticeKind = 'info'
    state.globalNotice =
      getLang() === 'ar'
        ? 'انتظر حتى يكتمل تجهيز المظللات قبل تغيير النافذة.'
        : 'Please wait for shader preparation to finish before switching views.'
    const slot = document.getElementById('globalNoticeSlot')
    if (slot) {
      slot.innerHTML = `<div class="vc-banner is-info" role="status">${esc(state.globalNotice)}</div>`
    }
    return
  }
  modeSwitchInFlight = true
  const appEl = document.getElementById('app')
  appEl?.classList.add('mode-switching')
  try {
    const fadeMs = prefersReducedMotion() ? 0 : 110
    if (fadeMs > 0) {
      await new Promise<void>((resolve) => window.setTimeout(resolve, fadeMs))
    }
    try {
      await invoke('set_window_mode', { mode })
    } catch {
      // Browser preview fallback.
    }
    state.appMode = mode
    state.globalNotice = ''
    renderApp()
    void syncViewportScale()
    await new Promise<void>((resolve) => window.requestAnimationFrame(() => resolve()))
  } finally {
    appEl?.classList.remove('mode-switching')
    modeSwitchInFlight = false
  }
}

function mountFullViewModule(
  view: ShellViewId,
  container: HTMLElement,
  ctx: ShellViewContext,
): void {
  const handleMount = (fn: (el: HTMLElement, c: ShellViewContext) => void | (() => void)) => {
    if (state.appMode !== 'full' || state.activeView !== view) return
    const res = fn(container, ctx)
    if (typeof res === 'function') {
      activeViewCleanup = res
    }
  }

  switch (view) {
    case 'play':
      handleMount(mountPlayView)
      break
    case 'graphics':
      handleMount(mountGraphicsView)
      break
    case 'controls':
      handleMount(mountControlsView)
      break
    case 'mods':
      state.globalNotice = ''
      state.globalNoticeKind = 'info'
      activeModsController = mountModsView({
        container,
        getConfig: () => state.config,
        onConfigPatch: (patch) => {
          state.config = { ...state.config, ...patch }
        },
      })
      break
    case 'system':
      handleMount(mountSystemView)
      break
  }
}

function renderActiveFullView(useViewTransition = false): void {
  const applySwap = () => {
    cleanupMounted()
    const host = document.getElementById('pane')
    const titleEl = document.getElementById('pageTitle')
    const subtitleEl = document.getElementById('pageSubtitle')
    const noticeSlot = document.getElementById('globalNoticeSlot')
    if (!host) return

    const isAr = getLang() === 'ar'
    const view = state.activeView
    const entry = NAV_ITEMS.find((item) => item.id === view)

    const pageHead = document.getElementById('pageHead')
    if (titleEl) {
      titleEl.textContent = entry ? (isAr ? entry.labelAr : entry.labelEn) : ''
    }
    if (pageHead) {
      pageHead.toggleAttribute('hidden', view === 'play')
    }
    if (subtitleEl) {
      const subs: Record<ShellViewId, { en: string; ar: string }> = {
        play: { en: '', ar: '' },
        graphics: {
          en: 'One-click PC optimization tiers tuned for smooth 1080p play.',
          ar: 'مستويات تحسين جاهزة بضغطة واحدة لأداء سلس بدقة 1080p.',
        },
        controls: {
          en: 'Switch between Keyboard & Mouse, PlayStation, or Xbox prompts.',
          ar: 'بدّل بين الكيبورد والماوس أو يد PlayStation أو Xbox بسهولة.',
        },
        mods: {
          en: 'Clean Performance Mode keeps zero overhead when mods are off.',
          ar: 'وضع الأداء النظيف يمنع تحميل أي مودات لأقصى سلاسة.',
        },
        system: {
          en: 'Saves Vault, PC health fixes, safe cache cleanup, and support logs.',
          ar: 'خزنة الحفظ، إصلاحات الجهاز، تنظيف الكاش بأمان، وسجلات الدعم.',
        },
      }
      subtitleEl.textContent = isAr ? subs[view].ar : subs[view].en
    }

    if (noticeSlot) {
      if (state.globalNotice) {
        noticeSlot.innerHTML = `<div class="vc-banner is-${state.globalNoticeKind}" role="status">${esc(state.globalNotice)}</div>`
      } else {
        noticeSlot.innerHTML = ''
      }
    }

    updateFooterProcessStatus()

    document.querySelectorAll<HTMLButtonElement>('.nav-item').forEach((btn) => {
      btn.setAttribute('aria-selected', btn.dataset.view === view ? 'true' : 'false')
    })

    host.innerHTML = ''
    const inner = document.createElement('div')
    inner.className = 'view-host'
    host.appendChild(inner)
    mountFullViewModule(view, inner, buildContext())

    if (useViewTransition) {
      const heading = titleEl && !document.getElementById('pageHead')?.hasAttribute('hidden')
        ? titleEl
        : host
      heading.setAttribute('tabindex', '-1')
      heading.focus({ preventScroll: true })
    }
  }

  const doc = document as Document & {
    startViewTransition?: (cb: () => void) => { finished: Promise<void> }
  }
  if (useViewTransition && typeof doc.startViewTransition === 'function' && !prefersReducedMotion()) {
    try {
      const vt = doc.startViewTransition(applySwap)
      void vt?.finished?.catch(() => undefined)
    } catch {
      applySwap()
    }
  } else {
    applySwap()
  }
}

function wireWindowControls(): void {
  const getWin = () => {
    try {
      return getCurrentWindow()
    } catch {
      return null
    }
  }
  document.querySelector<HTMLElement>('.titlebar')?.addEventListener('dblclick', (e) => {
    e.preventDefault()
  })
  document.getElementById('btnWinMin')?.addEventListener('click', () => void getWin()?.minimize())
  document.getElementById('btnWinClose')?.addEventListener('click', () => void getWin()?.close())
}

function renderFullShell(root: HTMLElement): void {
  const isAr = getLang() === 'ar'
  document.title = isAr ? 'مشغّل DukkanGames' : 'DukkanGames Launcher'

  const navMarkup = NAV_ITEMS.map(
    (item) => `
      <button
        type="button"
        class="nav-item"
        data-view="${item.id}"
        aria-selected="${state.activeView === item.id ? 'true' : 'false'}"
      >
        ${item.icon}
        <span class="nav-item-label">${esc(isAr ? item.labelAr : item.labelEn)}</span>
      </button>
    `,
  ).join('')

  root.innerHTML = `
    <div class="app-frame${state.maximized ? ' is-maximized' : ''}" id="appFrame">
      <header class="titlebar" data-tauri-drag-region>
        <div class="titlebar-brand" data-tauri-drag-region>
          <img class="titlebar-logo" src="${logoUrl}" alt="" aria-hidden="true" />
          <span class="titlebar-title" data-tauri-drag-region>${esc(isAr ? 'مشغّل DukkanGames' : 'DukkanGames Launcher')}</span>
          <span class="version-pill">${bdi(`v${APP_VERSION}`)}</span>
          <button type="button" class="vc-pill-btn" id="btnQuickPlayPop" title="${esc(isAr ? 'فتح نافذة التشغيل السريع' : 'Open Quick Play Popup')}">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="6 4 20 12 6 20 6 4"/></svg>
            <span>${esc(isAr ? 'تشغيل سريع' : 'Quick Play')}</span>
          </button>
          <button type="button" class="vc-pill-btn" id="btnTitleWizard" title="${esc(isAr ? 'فتح معالج الإعداد' : 'Open Setup Wizard')}">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 2l2.4 7.4H22l-6.2 4.5 2.4 7.4L12 16.8l-6.2 4.5 2.4-7.4L2 9.4h7.6z"/></svg>
            <span>${esc(isAr ? 'المعالج' : 'Wizard')}</span>
          </button>
        </div>
        <div class="titlebar-actions">
          <button type="button" class="vc-guide-link" id="btnGuideHeader" title="${esc(isAr ? 'دليل التشغيل الكامل' : 'Open Launcher Guide')}">
            <span>dukkangames.com/launcher-guide ↗</span>
          </button>
          <button type="button" class="vc-audio-btn${audioMuted ? ' is-muted' : ''}" id="btnAudioToggle" aria-pressed="${audioMuted ? 'true' : 'false'}" title="${esc(audioMuted ? (isAr ? 'تشغيل موسيقى المشغّل' : 'Unmute launcher music') : (isAr ? 'كتم موسيقى المشغّل' : 'Mute launcher music'))}">
            <span data-audio-on${audioMuted ? ' hidden' : ''}>${ICON_AUDIO_ON}</span>
            <span data-audio-off${audioMuted ? '' : ' hidden'}>${ICON_AUDIO_OFF}</span>
          </button>
          ${renderUpdateButtonHtml('btnTitleUpdate')}
          <button type="button" class="vc-pill-btn" id="btnLangToggle" title="${esc(tText('brand.langSwitchTooltip'))}">
            ${isAr ? 'English' : 'العربية'}
          </button>
          <div class="win-controls" aria-label="${esc(isAr ? 'أزرار النافذة' : 'Window controls')}">
            <button type="button" class="win-btn" id="btnWinMin" aria-label="${esc(isAr ? 'تصغير' : 'Minimize')}">
              <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><line x1="2" y1="6" x2="10" y2="6"/></svg>
            </button>
            <button type="button" class="win-btn is-close" id="btnWinClose" aria-label="${esc(isAr ? 'إغلاق' : 'Close')}">
              <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><line x1="2.5" y1="2.5" x2="9.5" y2="9.5"/><line x1="9.5" y1="2.5" x2="2.5" y2="9.5"/></svg>
            </button>
          </div>
        </div>
      </header>

      <div class="shell-body">
        <aside class="rail" aria-label="${esc(isAr ? 'القائمة الجانبية' : 'Navigation')}">
          <div class="rail-wordmark">
            <div class="rail-wordmark-badge">
              <img src="${logoUrl}" alt="" aria-hidden="true" />
            </div>
            <div class="rail-wordmark-copy">
              <span class="rail-wordmark-name">${esc(isAr ? 'دكّان الألعاب' : 'DukkanGames')}</span>
              <span class="rail-wordmark-sub">${bdi('Grand Theft Auto VI')}</span>
            </div>
          </div>

          <nav class="rail-nav" aria-label="${esc(isAr ? 'الأقسام الرئيسية' : 'Main sections')}">
            ${navMarkup}
          </nav>

          <div class="rail-footer">
            <div class="rail-quick-card">
              <span class="rail-quick-label">${esc(isAr ? 'اختصارات مفيدة' : 'Quick Access')}</span>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="btnRailQuickPop">${esc(isAr ? 'تشغيل سريع' : 'Quick Play')}</button>
            </div>
          </div>
        </aside>

        <main class="workspace">
          <header class="page-head" id="pageHead">
            <div>
              <h1 class="page-title" id="pageTitle"></h1>
              <p class="page-subtitle" id="pageSubtitle"></p>
            </div>
          </header>
          <div class="workspace-scroll">
            <div class="workspace-inner">
              <div id="globalNoticeSlot"></div>
              <div id="pane"></div>
            </div>
          </div>
        </main>
      </div>

      <footer class="statusbar">
        <div class="statusbar-group">
          <span class="status-dot" id="footerStatusDot" aria-hidden="true"></span>
          <span id="footerStatusText">${esc(isAr ? 'جاهز للعب' : 'Ready to play')}</span>
        </div>
        <div class="statusbar-group">
          <span>${bdi(`DukkanGames Launcher v${APP_VERSION}`)}</span>
        </div>
      </footer>
    </div>
  `

  root.querySelectorAll<HTMLButtonElement>('.nav-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      if (shaderPrepRunning) {
        state.globalNoticeKind = 'info'
        state.globalNotice =
          getLang() === 'ar'
            ? 'انتظر حتى يكتمل تجهيز المظللات قبل تغيير القسم.'
            : 'Please wait for shader preparation to finish before switching tabs.'
        const slot = document.getElementById('globalNoticeSlot')
        if (slot) slot.innerHTML = `<div class="vc-banner is-info" role="status">${esc(state.globalNotice)}</div>`
        return
      }
      const target = btn.dataset.view as ShellViewId | undefined
      if (target) {
        state.activeView = target
        state.globalNotice = ''
        renderActiveFullView(true)
      }
    })
  })

  document.getElementById('btnQuickPlayPop')?.addEventListener('click', () => void switchAppMode('quick-play'))
  document.getElementById('btnRailQuickPop')?.addEventListener('click', () => void switchAppMode('quick-play'))
  document.getElementById('btnTitleWizard')?.addEventListener('click', () => void switchAppMode('wizard'))
  document.getElementById('btnGuideHeader')?.addEventListener('click', openLauncherGuide)
  document.getElementById('btnAudioToggle')?.addEventListener('click', () => void toggleAudioMuted())
  document.getElementById('btnLangToggle')?.addEventListener('click', async () => {
    const next = getLang() === 'ar' ? 'en' : 'ar'
    try {
      await invoke('set_language', { language: next })
      setLang(next)
      renderApp()
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      state.globalNotice = msg
      state.globalNoticeKind = 'danger'
      const slot = document.getElementById('globalNoticeSlot')
      if (slot) {
        slot.innerHTML = `<div class="vc-banner is-danger" role="status">${esc(msg)}</div>`
      }
      const statusEl = document.getElementById('footerStatusText')
      if (statusEl) statusEl.textContent = msg
    }
  })

  bindUpdateButtons(root)
  wireWindowControls()
  renderActiveFullView()
}

function renderApp(): void {
  const root = document.getElementById('app')
  if (!root) return
  cleanupMounted()
  applyThemeToDocument(state.config.theme)
  applyDir(getLang())
  document.body.dataset.mode = state.appMode
  if (state.appMode !== 'full' && prefsSheetCleanup) {
    const cleanup = prefsSheetCleanup
    prefsSheetCleanup = null
    cleanup()
  }

  if (state.appMode === 'quick-play') {
    document.title = 'Grand Theft Auto VI'
    const cleanup = mountQuickPlayView(root, buildContext())
    if (typeof cleanup === 'function') activeViewCleanup = cleanup
    return
  }

  if (state.appMode === 'wizard') {
    document.title = getLang() === 'ar' ? 'إعداد دكّان الألعاب' : 'DukkanGames Setup'
    const cleanup = mountWizardView(root, buildContext())
    if (typeof cleanup === 'function') activeViewCleanup = cleanup
    updateAudioButtonUi()
    return
  }

  renderFullShell(root)
  updateAudioButtonUi()
}

async function init(): Promise<void> {
  // Initialize app-level launch pipeline singleton so EN↔AR remounts never kill active shader prep.
  getSharedLaunchPipeline(buildContext())
  // Apply direction early without premature render before launch mode resolves.
  applyDir(getLang())
  void syncViewportScale()
  window.setTimeout(() => void syncViewportScale(), 120)

  try {
    unlistenModeSwitch = await listen<{ mode?: AppMode; fromSteam?: boolean }>('app-mode-switch', (ev) => {
      const nextMode = ev.payload?.mode
      if (nextMode === 'quick-play' || nextMode === 'wizard' || nextMode === 'full') {
        if (shaderPrepRunning && nextMode !== state.appMode) {
          return
        }
        state.appMode = nextMode
        if (nextMode !== 'full' && prefsSheetCleanup) {
          const cleanup = prefsSheetCleanup
          prefsSheetCleanup = null
          cleanup()
        }
        if (typeof ev.payload?.fromSteam === 'boolean') {
          state.launchModeInfo = state.launchModeInfo
            ? { ...state.launchModeInfo, fromSteam: ev.payload.fromSteam }
            : {
                mode: nextMode,
                fromSteam: ev.payload.fromSteam,
                existingGameDetected: false,
                onboardingCompleted: true,
                gameDir: null,
                portDir: '',
                hasValidReceipt: false,
              }
        }
        renderApp()
        void syncViewportScale()
      }
    })
  } catch {
    // Browser preview without Tauri event bridge.
  }

  try {
    unlistenProcessStatus = await listen<ProcessStatus>('process-status', (ev) => {
      const st = ev.payload
      if (!st) return
      const active = Boolean(st.active)
      if (st.kind === 'shaders') {
        shaderPrepRunning = active
      } else if (!active) {
        shaderPrepRunning = false
      }
      const nextKind = active ? st.kind : null
      if (active && st.kind === 'play') {
        fadeStopHypeAudio(420)
      }
      applyProcessState(active, nextKind, true)
    })
  } catch {
    // Browser preview without Tauri event bridge.
  }

  void syncProcessState()

  try {
    const modeInfo = await invoke<LaunchModeInfo>('get_launch_mode')
    if (modeInfo && (modeInfo.mode === 'quick-play' || modeInfo.mode === 'wizard' || modeInfo.mode === 'full')) {
      state.launchModeInfo = modeInfo
      state.appMode = modeInfo.mode
    }
  } catch {
    // Browser preview fallback keeps full mode.
  }

  try {
    const boot = await invoke<{ config?: Config; definitions?: Definition[]; language?: string }>('bootstrap')
    if (boot?.config) state.config = boot.config
    if (Array.isArray(boot?.definitions)) state.definitions = boot.definitions
    if (boot?.language === 'ar' || boot?.language === 'en') {
      setLang(boot.language)
    } else {
      // Auto-detect Windows locale ONLY if user has no saved preference in localStorage.
      let hasSaved = false
      try {
        const raw = globalThis.localStorage?.getItem(LANG_STORAGE_KEY)
        hasSaved = raw === 'ar' || raw === 'en'
      } catch {
        hasSaved = false
      }
      if (!hasSaved) {
        const initState = await invoke<{ detectedLocale?: string }>('get_initial_state').catch(() => null)
        if (initState?.detectedLocale?.toLowerCase().startsWith('ar')) {
          setLang('ar')
        }
      }
    }
  } catch {
    // Browser preview without Tauri backend.
  }

  try {
    const muted = await invoke<boolean>('get_audio_muted')
    audioMuted = Boolean(muted)
  } catch {
    audioMuted = false
  }
  updateAudioButtonUi()

  renderApp()
  if (state.appMode === 'full' && !prefsSheetChecked) {
    prefsSheetChecked = true
    void (async () => {
      try {
        const summary = await invoke<UpgraderPrefsSummaryLike>('get_upgrader_prefs_summary')
        if (summary?.needsPrefsSheet === true && state.appMode === 'full' && !prefsSheetCleanup) {
          prefsSheetCleanup = mountFirstUpdatePrefsSheet(
            document.body,
            buildContext(),
            summary,
            () => {
              const cleanup = prefsSheetCleanup
              prefsSheetCleanup = null
              cleanup?.()
              renderApp()
            },
          )
        } else if (state.appMode !== 'full' && prefsSheetCleanup) {
          const cleanup = prefsSheetCleanup
          prefsSheetCleanup = null
          cleanup()
        }
      } catch (err) {
        console.warn('[prefs-sheet] get_upgrader_prefs_summary failed:', err)
      }
    })()
  }
  if (!audioMuted && !(state.running && activeProcessKind === 'play')) {
    startHypeAudioLoop()
  }
}

const handleViewportResize = (): void => {
  void syncViewportScale()
}

let dprMediaQuery: MediaQueryList | null = null
const attachDprListener = (): void => {
  if (typeof window.matchMedia !== 'function') return
  try {
    dprMediaQuery?.removeEventListener('change', attachDprListener)
  } catch {
    // Ignore listener cleanup errors.
  }
  try {
    dprMediaQuery = window.matchMedia(`(resolution: ${window.devicePixelRatio || 1}dppx)`)
    dprMediaQuery.addEventListener('change', () => {
      void syncViewportScale()
      attachDprListener()
    }, { once: true })
  } catch {
    // Ignore unsupported matchMedia resolution query.
  }
}
attachDprListener()

const handleToggleAudioEvent = (): void => {
  void toggleAudioMuted()
}
window.addEventListener('dukkan:toggle-audio', handleToggleAudioEvent)
window.addEventListener('resize', handleViewportResize)
window.visualViewport?.addEventListener('resize', handleViewportResize)

const handleWindowFocus = (): void => {
  if (focusSyncTimer !== null) {
    window.clearTimeout(focusSyncTimer)
  }
  focusSyncTimer = window.setTimeout(() => {
    focusSyncTimer = null
    void syncProcessState()
  }, 150)
}

window.addEventListener('focus', handleWindowFocus)

window.addEventListener('beforeunload', () => {
  window.removeEventListener('focus', handleWindowFocus)
  window.removeEventListener('resize', handleViewportResize)
  window.visualViewport?.removeEventListener('resize', handleViewportResize)
  window.removeEventListener('dukkan:toggle-audio', handleToggleAudioEvent)
  fadeStopHypeAudio(0)
  if (focusSyncTimer !== null) {
    window.clearTimeout(focusSyncTimer)
    focusSyncTimer = null
  }
  cleanupMounted()
  disposeSharedLaunchPipeline()
  if (unlistenModeSwitch) {
    unlistenModeSwitch()
    unlistenModeSwitch = null
  }
  if (unlistenProcessStatus) {
    unlistenProcessStatus()
    unlistenProcessStatus = null
  }
})

void init()
