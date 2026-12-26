import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import heroUrl from '../assets/gta-vi-hero.webp'
import logoUrl from '../assets/logo.png'
import {
  allowedFrameGenChoices,
  allowedResolutions,
  clampFrameGen,
  clampResolution,
  frameGenLabel,
  hardwareSummaryPill,
} from '../hardware-caps'
import { getLang, setLang, tHtml, tText } from '../i18n/index'
import { bindUpdateButtons, renderUpdateButtonHtml } from '../update-ui'
import {
  formatElapsed,
  getSharedLaunchPipeline,
  type LaunchPipelineState,
} from '../launch-pipeline'
import type {
  ArabicMode,
  ArabicProgress,
  Config,
  Hardware,
  InputMode,
  LmbPresetId,
  LmbStateDto,
  LmbValuePatch,
  ShellViewContext,
} from '../types'

interface ModListBrief {
  allOff?: boolean
  mods?: Array<{ enabled?: boolean }>
}

const DISCORD_URL = 'https://discord.gg/qaqUWy6CqY'

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const formatBidiTokens = (v: string): string =>
  esc(v).replace(
    /(\d+\+?\s*GB|[A-Za-z][A-Za-z0-9+.\-]*(?:\s+[A-Za-z0-9+.\-]+)*)/g,
    '<bdi dir="ltr" class="ltr-isolate">$1</bdi>',
  )

const normalizeArabicMode = (raw?: string | null): ArabicMode => {
  if (raw === 'subtitles' || raw === 'full') return raw
  return 'off'
}

const TIER_OPTIONS: Array<{ id: Exclude<LmbPresetId, 'custom'>; en: string; ar: string; detail?: string }> = [
  { id: 'ultra_low_6gb', en: 'Ultra-Low · 6 GB', ar: 'منخفض جداً · 6 GB', detail: '6 GB · 40 FPS · No FG · 1080p' },
  { id: 'low_spec_8gb', en: 'Low-Spec · 8 GB', ar: 'مواصفات اقتصادية · 8 GB', detail: '8 GB · 40 FPS · No FG · 1080p' },
  { id: 'series_s', en: 'Xbox Series S', ar: 'Xbox Series S' },
  { id: 'series_x', en: 'Xbox Series X', ar: 'Xbox Series X' },
  { id: 'ps5_pro', en: 'PS5 Pro', ar: 'PS5 Pro' },
  { id: 'high_end_pc', en: 'High-End PC', ar: 'حاسوب فائق' },
  { id: 'exp_crisp_rt', en: 'Crisp RT · 8 GB (Experimental)', ar: 'إضاءة أوضح · 8 GB (تجريبي)' },
  { id: 'exp_ray_recon', en: 'Ray Reconstruction · RTX (Experimental)', ar: 'إعادة بناء الأشعة · RTX (تجريبي)' },
]

const VALID_PRESETS: Record<LmbPresetId, true> = {
  ultra_low_6gb: true,
  low_spec_8gb: true,
  series_s: true,
  series_x: true,
  ps5_pro: true,
  high_end_pc: true,
  exp_crisp_rt: true,
  exp_ray_recon: true,
  custom: true,
}

const normalizePresetId = (raw?: string | null): LmbPresetId => {
  const norm = (raw ?? '').trim().toLowerCase()
  if (norm && norm in VALID_PRESETS) return norm as LmbPresetId
  return 'series_s'
}

const ICON_KB = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="6" width="20" height="12" rx="2.5"/><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10"/></svg>`
const ICON_PS = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6.5 9.5h11a4 4 0 0 1 3.8 5.2l-.7 2.4a2.2 2.2 0 0 1-3.7.8L15 16H9l-1.9 1.9a2.2 2.2 0 0 1-3.7-.8l-.7-2.4A4 4 0 0 1 6.5 9.5Z"/><path d="M8 12.7h2M9 11.7v2M15.3 12.3h.01M16.7 13.7h.01"/></svg>`
const ICON_XBOX = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M7.5 6.8c2.1 1.4 3.6 3 4.5 5.2.9-2.2 2.4-3.8 4.5-5.2M6.8 16.8c1.7-2.2 3.5-3.8 5.2-4.8 1.7 1 3.5 2.6 5.2 4.8"/></svg>`
const ICON_PLAY = `<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5.5v13l11-6.5z"/></svg>`
const ICON_STOP = `<svg width="13" height="13" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>`
const ICON_DISCORD = `<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M20.317 4.37a19.79 19.79 0 0 0-4.885-1.515.074.074 0 0 0-.079.037c-.21.375-.444.864-.608 1.25a18.27 18.27 0 0 0-5.487 0 12.64 12.64 0 0 0-.617-1.25.077.077 0 0 0-.079-.037A19.736 19.736 0 0 0 3.677 4.37a.07.07 0 0 0-.032.027C.533 9.046-.32 13.58.099 18.057a.082.082 0 0 0 .031.057 19.9 19.9 0 0 0 5.993 3.03.078.078 0 0 0 .084-.028c.462-.63.874-1.295 1.226-1.994a.076.076 0 0 0-.041-.106 13.107 13.107 0 0 1-1.872-.892.077.077 0 0 1-.008-.128 10.2 10.2 0 0 0 .372-.292.074.074 0 0 1 .077-.01c3.928 1.793 8.18 1.793 12.062 0a.074.074 0 0 1 .078.01c.12.098.246.198.373.292a.077.077 0 0 1-.006.127 12.299 12.299 0 0 1-1.873.892.077.077 0 0 0-.041.107c.36.698.772 1.362 1.225 1.993a.076.076 0 0 0 .084.028 19.839 19.839 0 0 0 6.002-3.03.077.077 0 0 0 .032-.054c.5-5.177-.838-9.674-3.549-13.66a.061.061 0 0 0-.031-.028ZM8.02 15.33c-1.183 0-2.157-1.085-2.157-2.419 0-1.333.956-2.419 2.157-2.419 1.21 0 2.176 1.096 2.157 2.42 0 1.333-.956 2.418-2.157 2.418Zm7.975 0c-1.183 0-2.157-1.085-2.157-2.419 0-1.333.955-2.419 2.157-2.419 1.21 0 2.176 1.096 2.157 2.42 0 1.333-.946 2.418-2.157 2.418Z"/></svg>`
const ICON_MIN = `<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><path d="M2 6h8"/></svg>`
const ICON_CLOSE = `<svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><path d="M2.5 2.5l7 7M9.5 2.5l-7 7"/></svg>`
const ICON_GEAR = `<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>`

export function mountQuickPlayView(container: HTMLElement, ctx: ShellViewContext): () => void {
  let disposed = false
  let drawerOpen = false
  let busy = false
  let isGameRunning = ctx.isRunning()
  let lastExitAt = 0
  let toast = ''
  let toastIsErr = false
  let toastTimer: number | null = null
  let rafId = 0
  let padAPressedPrev = false
  let hw: Hardware | null = null
  let lmbState: LmbStateDto | null = null
  let recommendedTier: LmbPresetId = 'series_s'
  let cleanMode = true
  let arabicMode: ArabicMode = normalizeArabicMode(ctx.config.arabicMode)
  let arabicBusy = false
  let unlistenArabic: UnlistenFn | null = null
  const pipeline = getSharedLaunchPipeline(ctx)
  let pipelineState: LaunchPipelineState = pipeline.getSnapshot()
  let lastRenderedPrepMode: 'dock' | 'active' | 'error' | null = null
  let mountedLang: 'en' | 'ar' | null = null

  const currentFgBackend = (): string =>
    lmbState?.values['graphics.fg_backend'] ?? ctx.config.launch.frameGenerator

  const currentUseMfg = (): boolean =>
    lmbState?.values['graphics.mfg_unlocker'] === 'auto' || Boolean(ctx.config.launch.useMfgUnlocker)

  const currentPipelineFgBackend = (): string | undefined => lmbState?.pipeline?.fgBackend

  const currentTierId = (): LmbPresetId => {
    if (lmbState?.activePreset) return normalizePresetId(lmbState.activePreset)
    if (ctx.config.autoTuneMode === 'custom') return 'custom'
    return normalizePresetId(ctx.config.hardwareTier || ctx.config.autoTuneMode || recommendedTier)
  }

  const currentTierLabel = (isAr = getLang() === 'ar'): string => {
    const id = currentTierId()
    if (id === 'custom') return isAr ? 'مخصص (يدوي)' : 'Custom (Manual)'
    const found = TIER_OPTIONS.find((t) => t.id === id)
    if (found) return isAr ? found.ar : found.en
    return id
  }

  const currentFgChoices = (): string[] =>
    allowedFrameGenChoices(hw, currentFgBackend(), currentUseMfg(), currentPipelineFgBackend())

  const currentFgValue = (): string => {
    const meta = lmbState?.settings.find(
      (s) => s.key === 'fg_multiplier' || s.id === 'graphics.fg_multiplier' || s.key === 'frame_generation',
    )
    const raw =
      (meta ? lmbState?.values[meta.id] ?? lmbState?.values[`${meta.section}.${meta.key}`] ?? lmbState?.values[meta.key] : undefined) ??
      lmbState?.values['graphics.fg_multiplier'] ??
      lmbState?.values.fg_multiplier ??
      '2x'
    return clampFrameGen(raw, currentFgChoices())
  }

  const currentResValue = (): string => {
    const resChoices = allowedResolutions(hw, 'quick')
    const rawLmb = (lmbState?.values['display.resolution'] ?? '').trim()
    const resolved =
      rawLmb && rawLmb.toLowerCase() !== 'match_monitor'
        ? rawLmb
        : hw?.monitorMaxWidth && hw?.monitorMaxHeight
          ? `${hw.monitorMaxWidth}x${hw.monitorMaxHeight}`
          : ctx.config.launch.resolution || '1920x1080'
    return clampResolution(resolved, resChoices)
  }

  const patchPlayButton = () => {
    const btn = container.querySelector<HTMLButtonElement>('#qpPlayBtn')
    if (!btn) return
    const isAr = getLang() === 'ar'
    btn.disabled = busy
    btn.dataset.btnAction = isGameRunning ? 'stop' : 'play'
    btn.classList.toggle('is-stop', isGameRunning)
    btn.innerHTML = busy
      ? `<span>${isAr ? 'جارٍ التشغيل…' : 'Starting…'}</span>`
      : isGameRunning
        ? `${ICON_STOP}<span>${isAr ? 'إيقاف اللعبة' : 'STOP GAME'}</span>`
        : `${ICON_PLAY}<span>${isAr ? 'العب GTA VI' : 'PLAY GTA VI'}</span>`
  }

  const patchToast = () => {
    const shell = container.querySelector('.qp-shell')
    if (!shell) return
    let el = shell.querySelector<HTMLElement>('.qp-toast')
    if (!toast) {
      el?.remove()
      return
    }
    if (!el) {
      el = document.createElement('div')
      el.className = 'qp-toast'
      el.setAttribute('role', 'status')
      shell.insertBefore(el, shell.querySelector('.qp-center'))
    }
    el.classList.toggle('is-err', toastIsErr)
    el.textContent = toast
  }

  const rebuildSelectOptions = () => {
    const isAr = getLang() === 'ar'
    const fgSel = container.querySelector<HTMLSelectElement>('#qpFgSelect')
    if (fgSel) {
      const choices = currentFgChoices()
      const current = currentFgValue()
      fgSel.innerHTML = choices
        .map(
          (fg) =>
            `<option value="${esc(fg)}"${current === fg ? ' selected' : ''}>${esc(frameGenLabel(fg, hw, currentFgBackend(), isAr, currentPipelineFgBackend()))}</option>`,
        )
        .join('')
      fgSel.value = current
    }
    const resSel = container.querySelector<HTMLSelectElement>('#qpResSelect')
    if (resSel) {
      const choices = allowedResolutions(hw, 'quick')
      const current = currentResValue()
      resSel.innerHTML = choices
        .map((r) => `<option value="${esc(r)}"${current === r ? ' selected' : ''}>${esc(r)}</option>`)
        .join('')
      resSel.value = current
    }
    const pill = container.querySelector<HTMLElement>('#qpHwPill')
    if (pill) {
      pill.innerHTML = bdi(hardwareSummaryPill(hw, currentFgBackend(), currentUseMfg(), currentPipelineFgBackend()))
    }
  }

  const patchPresetChip = () => {
    const isAr = getLang() === 'ar'
    const chip = container.querySelector<HTMLButtonElement>('#qpTierChipBtn')
    if (chip) {
      const label = currentTierLabel(isAr)
      chip.innerHTML = isAr ? formatBidiTokens(label) : esc(label)
    }
    const sel = container.querySelector<HTMLSelectElement>('#qpTierSelect')
    if (sel) {
      sel.value = currentTierId()
    }
  }

  const patchArabicButtons = () => {
    container.querySelectorAll<HTMLButtonElement>('[data-qp-arabic]').forEach((btn) => {
      btn.classList.toggle('is-active', btn.dataset.qpArabic === arabicMode)
      btn.disabled = arabicBusy
    })
  }

  const inputHintHtml = (mode: InputMode): string => {
    if (mode === 'playstation') return tHtml('ovh.quickPlay.inputHintPs')
    if (mode === 'xbox') return tHtml('ovh.quickPlay.inputHintXbox')
    return tHtml('ovh.quickPlay.inputHintMnk')
  }

  const patchInputButtons = () => {
    const mode = activeInputMode()
    container.querySelectorAll<HTMLButtonElement>('[data-qp-input]').forEach((btn) => {
      btn.classList.toggle('is-active', btn.dataset.qpInput === mode)
    })
    const hintEl = container.querySelector<HTMLElement>('#qpInputHint')
    if (hintEl) hintEl.innerHTML = inputHintHtml(mode)
  }

  const patchPrepOverlay = () => {
    const ps = pipelineState
    const card = container.querySelector<HTMLElement>('.qp-prep-card')
    if (!card || ps.phase === 'idle' || ps.phase === 'error') return
    const title = card.querySelector<HTMLElement>('.qp-prep-title')
    if (title) title.textContent = ps.title
    const pct = ps.percent !== null ? ps.percent : 30
    const counter =
      ps.done !== null && ps.total !== null && ps.total > 0
        ? `${ps.done.toLocaleString()} / ${ps.total.toLocaleString()}`
        : ''
    const meta = card.querySelector<HTMLElement>('.qp-prep-meta')
    if (meta) {
      meta.innerHTML = bdi(counter ? `${pct}% · ${counter}` : ps.percent !== null ? `${pct}%` : formatElapsed(ps.elapsedSec))
    }
    const fill = card.querySelector<HTMLElement>('.qp-prep-fill')
    if (fill) fill.style.width = `${pct}%`
    const isAr = getLang() === 'ar'
    const stages = isAr
      ? ['1. الحزم والتعريفات', '2. تجهيز المظللات', '3. تشغيل اللعبة']
      : ['1. Drivers & Runtimes', '2. Compiling Shaders', '3. Launching GTA VI']
    card.querySelectorAll<HTMLElement>('.qp-step-pill').forEach((pill, idx) => {
      const step = idx + 1
      pill.classList.toggle('is-done', step < ps.stageIndex)
      pill.classList.toggle('is-active', step === ps.stageIndex)
      pill.textContent = `${step < ps.stageIndex ? '✓ ' : ''}${stages[idx]}`
    })
    const footText = card.querySelector<HTMLElement>('.qp-prep-foot > span')
    if (footText) footText.textContent = ps.detail
    const elapsedEl = card.querySelector<HTMLElement>('.qp-prep-elapsed')
    if (elapsedEl) elapsedEl.innerHTML = ps.elapsedSec > 0 ? bdi(formatElapsed(ps.elapsedSec)) : ''
  }

  const patchHydratedFields = () => {
    patchPresetChip()
    patchPlayButton()
    const cleanCheck = container.querySelector<HTMLInputElement>('#qpCleanModeCheck')
    if (cleanCheck) cleanCheck.checked = cleanMode
    rebuildSelectOptions()
  }

  const applyProcessState = (running: boolean, _kind?: string | null) => {
    const wasRunning = isGameRunning
    isGameRunning = running
    if (wasRunning && !running) {
      lastExitAt = performance.now()
      padAPressedPrev = true
      if (pipelineState.phase !== 'idle' && pipelineState.phase !== 'error') {
        pipeline.notifyProcessExit()
      }
    }
    patchPlayButton()
  }

  const showToast = (msg: string, isErr = false) => {
    if (disposed) return
    toast = msg
    toastIsErr = isErr
    if (toastTimer !== null) window.clearTimeout(toastTimer)
    toastTimer = window.setTimeout(() => {
      toast = ''
      toastTimer = null
      if (!disposed) patchToast()
    }, 4200)
    patchToast()
  }

  const getWin = () => {
    try {
      return getCurrentWindow()
    } catch {
      return null
    }
  }

  const activeInputMode = (): InputMode => {
    const raw = ctx.config.launch.inputMode
    if (raw === 'playstation' || raw === 'xbox') return raw
    return 'mnk'
  }

  const triggerPlayOrStop = async (_source: 'click' | 'keyboard' | 'gamepad' = 'click') => {
    if (busy || disposed) return
    const pipeBusy = pipelineState.phase !== 'idle' && pipelineState.phase !== 'error'
    if (pipeBusy) return
    const playBtn = container.querySelector<HTMLButtonElement>('#qpPlayBtn')
    const action = playBtn?.dataset.btnAction ?? (isGameRunning ? 'stop' : 'play')
    if (action === 'stop' || isGameRunning) {
      busy = true
      patchPlayButton()
      try {
        const synced = await ctx.syncProcessState().catch(() => null)
        if (synced && !synced.active) {
          applyProcessState(false, synced.kind)
          return
        }
        await ctx.stopGame()
        showToast(getLang() === 'ar' ? 'تم إيقاف اللعبة.' : 'Game stopped.')
      } catch (err) {
        showToast(String(err), true)
      } finally {
        busy = false
        if (!disposed) patchPlayButton()
      }
      return
    }
    if (lastExitAt > 0 && performance.now() - lastExitAt < 800) return
    drawerOpen = false
    patchSlots()
    await pipeline.start()
  }

  const onKeyDown = (e: KeyboardEvent) => {
    if (disposed || drawerOpen) return
    if (pipelineState.phase !== 'idle' && pipelineState.phase !== 'error') return
    const tag = (e.target as HTMLElement | null)?.tagName?.toLowerCase()
    if (tag === 'input' || tag === 'select' || tag === 'textarea' || tag === 'button') return
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      void triggerPlayOrStop('keyboard')
    }
  }

  const pollGamepad = () => {
    rafId = 0
    if (disposed || !document.hasFocus()) return
    try {
      if (
        !drawerOpen &&
        (pipelineState.phase === 'idle' || pipelineState.phase === 'error') &&
        navigator.getGamepads
      ) {
        const pads = navigator.getGamepads()
        let pressedNow = false
        for (const pad of pads) {
          if (pad && pad.buttons[0]?.pressed) {
            pressedNow = true
            break
          }
        }
        if (pressedNow && !padAPressedPrev) {
          void triggerPlayOrStop('gamepad')
        }
        padAPressedPrev = pressedNow
      }
    } catch {
      // Ignore sandboxed gamepad errors
    }
    if (!disposed && document.hasFocus()) {
      rafId = window.requestAnimationFrame(pollGamepad)
    }
  }

  const startGamepadLoop = () => {
    if (!disposed && !rafId && document.hasFocus()) {
      rafId = window.requestAnimationFrame(pollGamepad)
    }
  }

  const onWindowFocus = () => {
    if (disposed) return
    padAPressedPrev = true
    startGamepadLoop()
    void ctx.syncProcessState().then((st) => {
      if (!disposed) applyProcessState(st.active, st.kind)
    }).catch(() => undefined)
  }

  const onWindowBlur = () => {
    if (rafId) {
      window.cancelAnimationFrame(rafId)
      rafId = 0
    }
  }

  const applyLanguage = async (lang: 'en' | 'ar') => {
    try {
      await invoke('set_language', { language: lang })
      setLang(lang)
      ctx.refreshLang()
    } catch (err) {
      if (!disposed) {
        showToast(
          lang === 'ar'
            ? `تعذّر تغيير لغة الواجهة: ${String(err)}`
            : `Failed to switch interface language: ${String(err)}`,
          true,
        )
      }
    }
  }

  const applyArabicMod = async (mode: ArabicMode) => {
    if (arabicBusy || disposed) return
    arabicBusy = true
    patchArabicButtons()
    let localUnlisten: UnlistenFn | null = null
    try {
      localUnlisten = await listen<ArabicProgress>('arabic-progress', (ev) => {
        if (disposed) return
        const p = ev.payload
        if (!p) return
        const pct = p.total && p.total > 0 ? Math.min(100, Math.round((p.bytes / p.total) * 100)) : null
        const label = p.message || p.stage || (getLang() === 'ar' ? 'جارٍ تجهيز التعريب…' : 'Preparing Arabic pack…')
        showToast(pct !== null ? `${label} (${pct}%)` : label)
      })
      unlistenArabic = localUnlisten
      if (disposed) {
        localUnlisten()
        if (unlistenArabic === localUnlisten) unlistenArabic = null
        return
      }
      await invoke('set_arabic_mod', {
        larpExe: ctx.config.paths.larpExe,
        mode,
        font: ctx.config.arabicFont,
        downloadIfMissing: true,
      })
      if (disposed) return
      arabicMode = mode
      ctx.setConfig({ ...ctx.config, arabicMode: mode })
      await ctx.saveConfig()
      if (!disposed) {
        const isAr = getLang() === 'ar'
        const msg =
          mode === 'off'
            ? isAr ? 'لغة اللعبة: EN' : 'Game language: English'
            : mode === 'subtitles'
              ? isAr ? 'لغة اللعبة: ترجمة عربية' : 'Game language: Arabic Subtitles'
              : isAr ? 'لغة اللعبة: عربي كامل' : 'Game language: Full Arabic'
        showToast(msg)
      }
    } catch (err) {
      if (!disposed) {
        const isAr = getLang() === 'ar'
        showToast(
          isAr ? `تعذّر تطبيق تعريب اللعبة: ${String(err)}` : `Failed to update game Arabic: ${String(err)}`,
          true,
        )
      }
    } finally {
      if (localUnlisten) {
        localUnlisten()
        if (unlistenArabic === localUnlisten) unlistenArabic = null
      }
      arabicBusy = false
      if (!disposed) patchArabicButtons()
    }
  }

  const applyInputMode = async (mode: InputMode) => {
    const prevConfig = ctx.config
    const next: Config = {
      ...prevConfig,
      launch: { ...prevConfig.launch, inputMode: mode },
    }
    ctx.setConfig(next)
    patchInputButtons()
    try {
      await ctx.saveConfig()
      const isAr = getLang() === 'ar'
      const msg =
        mode === 'playstation'
          ? isAr
            ? 'تم تثبيت رموز PlayStation (الكيبورد والماوس يعملان دائماً).'
            : 'Button icons locked to PlayStation (keyboard & mouse still work).'
          : mode === 'xbox'
            ? isAr
              ? 'تم تثبيت رموز Xbox (الكيبورد والماوس يعملان دائماً).'
              : 'Button icons locked to Xbox (keyboard & mouse still work).'
            : isAr
              ? 'تم تثبيت رموز الكيبورد والماوس (اليد المتصلة تعمل دائماً).'
              : 'Button icons locked to Keyboard & Mouse (connected controllers still work).'
      showToast(msg)
    } catch (err) {
      ctx.setConfig(prevConfig)
      if (!disposed) patchInputButtons()
      showToast(String(err), true)
    }
  }

  const applyQuickTier = async (tierId: string) => {
    const isAr = getLang() === 'ar'
    try {
      const nextState = await invoke<LmbStateDto>('lmb_apply_preset', { presetId: tierId })
      lmbState = nextState
      recommendedTier = normalizePresetId(nextState.recommendedPreset)
      const preset = normalizePresetId(nextState.activePreset)
      const next: Config = {
        ...ctx.config,
        autoTuneMode: preset as Config['autoTuneMode'],
        hardwareTier: preset === 'custom' ? '' : preset,
        launch: {
          ...ctx.config.launch,
          console: nextState.effectiveConsole || ctx.config.launch.console,
        },
      }
      ctx.setConfig(next)
      await ctx.saveConfig()
      patchPresetChip()
      rebuildSelectOptions()
      showToast(isAr ? 'تم تطبيق إعدادات الأداء فوراً.' : 'Performance preset applied.')
    } catch (err) {
      showToast(String(err), true)
    }
  }

  const renderPrepOverlay = (isAr: boolean): string => {
    const ps = pipelineState
    if (ps.phase === 'error') {
      return `
        <section class="qp-prep-card" role="alert">
          <div class="qp-prep-head">
            <h2 class="qp-prep-title">${esc(ps.title)}</h2>
          </div>
          <div style="font-size:12.5px;color:#fecdd3;line-height:1.45;">${esc(ps.detail)}</div>
          <div class="qp-prep-foot">
            <div style="display:flex;gap:8px;flex-wrap:wrap;">
              ${ps.needsWizard ? `<button type="button" class="qp-sub-btn" id="qpOpenWizardBtn">${isAr ? 'فتح معالج الإعداد' : 'Open Setup Wizard'}</button>` : `<button type="button" class="qp-sub-btn" id="qpRetryBtn">${isAr ? 'إعادة المحاولة' : 'Retry'}</button>`}
              <button type="button" class="qp-sub-btn" id="qpDismissErrBtn">${isAr ? 'رجوع' : 'Back'}</button>
            </div>
          </div>
        </section>`
    }

    const stages = isAr
      ? ['1. الحزم والتعريفات', '2. تجهيز المظللات', '3. تشغيل اللعبة']
      : ['1. Drivers & Runtimes', '2. Compiling Shaders', '3. Launching GTA VI']
    const pct = ps.percent !== null ? ps.percent : 30
    const counter =
      ps.done !== null && ps.total !== null && ps.total > 0
        ? `${ps.done.toLocaleString()} / ${ps.total.toLocaleString()}`
        : ''

    return `
      <section class="qp-prep-card" role="status" aria-live="polite">
        <div class="qp-prep-head">
          <h2 class="qp-prep-title">${esc(ps.title)}</h2>
          <span class="qp-prep-meta">${bdi(counter ? `${pct}% · ${counter}` : ps.percent !== null ? `${pct}%` : formatElapsed(ps.elapsedSec))}</span>
        </div>
        <div class="qp-stepper">
          ${stages
            .map((label, idx) => {
              const step = idx + 1
              const cls = step < ps.stageIndex ? ' is-done' : step === ps.stageIndex ? ' is-active' : ''
              return `<div class="qp-step-pill${cls}">${step < ps.stageIndex ? '✓ ' : ''}${esc(label)}</div>`
            })
            .join('')}
        </div>
        <div class="qp-prep-track">
          <div class="qp-prep-fill" style="width:${pct}%"></div>
        </div>
        <div class="qp-prep-foot">
          <span style="flex:1;min-width:200px;">${esc(ps.detail)}</span>
          <div style="display:flex;align-items:center;gap:8px;">
            <span class="qp-prep-elapsed" style="color:#94a3b8;font-weight:700;">${ps.elapsedSec > 0 ? bdi(formatElapsed(ps.elapsedSec)) : ''}</span>
            ${ps.canCancel ? `<button type="button" class="qp-sub-btn is-danger" id="qpCancelPrepBtn">${isAr ? 'إلغاء' : 'Cancel'}</button>` : ''}
          </div>
        </div>
      </section>`
  }

  const renderBottomHtml = (isAr: boolean): string => {
    const running = isGameRunning
    const mode = activeInputMode()
    const inPrep = pipelineState.phase !== 'idle'
    if (inPrep) return renderPrepOverlay(isAr)
    return `
      <section class="qp-dock" aria-label="${isAr ? 'التشغيل السريع' : 'Quick Play Controls'}">
        <div class="qp-cta-col">
          <button type="button" class="qp-play-btn${running ? ' is-stop' : ''}" id="qpPlayBtn" data-btn-action="${running ? 'stop' : 'play'}" ${busy ? 'disabled' : ''}>
            ${
              busy
                ? `<span>${isAr ? 'جارٍ التشغيل…' : 'Starting…'}</span>`
                : running
                  ? `${ICON_STOP}<span>${isAr ? 'إيقاف اللعبة' : 'STOP GAME'}</span>`
                  : `${ICON_PLAY}<span>${isAr ? 'العب GTA VI' : 'PLAY GTA VI'}</span>`
            }
          </button>
          <div class="qp-sub-actions">
            <button type="button" class="qp-sub-btn" id="qpTweaksBtn">${ICON_GEAR}<span>${isAr ? 'إعدادات سريعة' : 'Quick Settings'}</span></button>
            <button type="button" class="qp-sub-btn" id="qpFullBtn">${isAr ? 'فتح مشغّل DukkanGames' : 'Open DukkanGames Launcher'}</button>
          </div>
        </div>

        <div class="qp-controls" style="min-width:0;gap:5px;">
          <div class="qp-group-row" style="flex-wrap:nowrap;gap:8px;justify-content:space-between;">
            <span class="qp-label" style="white-space:nowrap;">${isAr ? 'لغة اللعبة' : 'Game Language'}</span>
            <div class="qp-lang-seg" role="group" aria-label="${isAr ? 'لغة اللعبة' : 'Game Language'}" style="flex-wrap:nowrap;">
              <button type="button" class="qp-lang-btn${arabicMode === 'off' ? ' is-active' : ''}" data-qp-arabic="off"${arabicBusy ? ' disabled' : ''}>EN</button>
              <button type="button" class="qp-lang-btn${arabicMode === 'subtitles' ? ' is-active' : ''}" data-qp-arabic="subtitles"${arabicBusy ? ' disabled' : ''}>${isAr ? 'ترجمة عربية' : 'Arabic Subtitles'}</button>
              <button type="button" class="qp-lang-btn${arabicMode === 'full' ? ' is-active' : ''}" data-qp-arabic="full"${arabicBusy ? ' disabled' : ''}>${isAr ? 'عربي كامل' : 'Full Arabic'}</button>
            </div>
          </div>

          <div class="qp-input-grid" role="group" aria-label="${isAr ? 'طريقة التحكم' : 'Controls'}">
            <button type="button" class="qp-input-card${mode === 'mnk' ? ' is-active' : ''}" data-qp-input="mnk" style="height:52px;" title="${esc(tText('ovh.quickPlay.inputHintMnk'))}">
              ${ICON_KB}
              <span>${isAr ? 'كيبورد وماوس' : 'Keyboard & Mouse'}</span>
            </button>
            <button type="button" class="qp-input-card${mode === 'playstation' ? ' is-active' : ''}" data-qp-input="playstation" style="height:52px;" title="${esc(isAr ? 'يثبّت رموز الأزرار ليد PlayStation مع استمرار عمل الكيبورد والماوس.' : tText('ovh.quickPlay.inputHintPs'))}">
              ${ICON_PS}
              <span>${bdi('PlayStation')}</span>
            </button>
            <button type="button" class="qp-input-card${mode === 'xbox' ? ' is-active' : ''}" data-qp-input="xbox" style="height:52px;" title="${esc(isAr ? 'يثبّت رموز الأزرار ليد Xbox مع استمرار عمل الكيبورد والماوس.' : tText('ovh.quickPlay.inputHintXbox'))}">
              ${ICON_XBOX}
              <span>${bdi('Xbox')}</span>
            </button>
          </div>
          <p id="qpInputHint" style="margin:0;font-size:10.5px;line-height:1.25;color:var(--vc-fg-muted);">${inputHintHtml(mode)}</p>
        </div>
      </section>`
  }

  const renderDrawerHtml = (isAr: boolean): string => {
    if (!drawerOpen || pipelineState.phase !== 'idle') return ''
    const tierId = currentTierId()
    const resChoices = allowedResolutions(hw, 'quick')
    const currentRes = currentResValue()
    const fgChoices = currentFgChoices()
    const currentFg = currentFgValue()
    const hwPill = hardwareSummaryPill(hw, currentFgBackend(), currentUseMfg(), currentPipelineFgBackend())
    return `
      <div class="qp-drawer" role="dialog" aria-label="${isAr ? 'إعدادات سريعة' : 'Quick Settings'}">
        <div class="qp-drawer-head">
          <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
            <h2 class="qp-drawer-title">${isAr ? 'إعدادات سريعة' : 'Quick Settings'}</h2>
            <span class="qp-hw-pill" id="qpHwPill">${bdi(hwPill)}</span>
          </div>
          <button type="button" class="qp-sub-btn" id="qpCloseDrawer">${ICON_CLOSE}<span>${isAr ? 'تم' : 'Done'}</span></button>
        </div>
        <div class="qp-drawer-grid">
          <label class="qp-field">
            <span class="qp-label">${isAr ? 'مستوى أداء الجهاز' : 'PC Optimization Tier'}</span>
            <select class="qp-select" id="qpTierSelect">
              <option value="custom" disabled hidden${tierId === 'custom' ? ' selected' : ''}>${isAr ? 'مخصص (يدوي)' : 'Custom (Manual)'}</option>
              ${TIER_OPTIONS.map(
                (opt) => {
                  const base = isAr ? opt.ar : opt.en
                  const text = opt.detail ? `${base} (${opt.detail})` : base
                  return `<option value="${opt.id}"${tierId === opt.id ? ' selected' : ''}>${recommendedTier === opt.id ? '★ ' : ''}${esc(text)}</option>`
                },
              ).join('')}
            </select>
          </label>
          <label class="qp-field">
            <span class="qp-label">${isAr ? 'توليد الإطارات (ذكي)' : 'Frame Generation (Hardware Matched)'}</span>
            <select class="qp-select" id="qpFgSelect">
              ${fgChoices
                .map(
                  (fg) =>
                    `<option value="${fg}"${currentFg === fg ? ' selected' : ''}>${esc(frameGenLabel(fg, hw, currentFgBackend(), isAr, currentPipelineFgBackend()))}</option>`,
                )
                .join('')}
            </select>
          </label>
          <label class="qp-field">
            <span class="qp-label">${isAr ? 'الدقة (حد أقصى للشاشة)' : 'Resolution (Monitor Max)'}</span>
            <select class="qp-select" id="qpResSelect">
              ${resChoices.map((r) => `<option value="${r}"${currentRes === r ? ' selected' : ''}>${r}</option>`).join('')}
            </select>
          </label>
          <label class="vc-toggle" style="align-self:end;padding-bottom:6px;">
            <input type="checkbox" id="qpCleanModeCheck"${cleanMode ? ' checked' : ''} />
            <span style="font-size:12px;">${isAr ? 'وضع الأداء النظيف (بدون مودات لتجربة سلسة 100%)' : 'Clean Performance Mode (Zero Mods)'}</span>
          </label>
        </div>
      </div>`
  }

  const bindSlotHandlers = () => {
    container.querySelector('#qpPlayBtn')?.addEventListener('click', () => void triggerPlayOrStop())
    container.querySelector('#qpTweaksBtn')?.addEventListener('click', () => {
      drawerOpen = !drawerOpen
      patchSlots()
    })
    container.querySelector('#qpCloseDrawer')?.addEventListener('click', () => {
      drawerOpen = false
      patchSlots()
    })
    container.querySelector('#qpFullBtn')?.addEventListener('click', () => void ctx.switchAppMode('full'))
    container.querySelector('#qpCancelPrepBtn')?.addEventListener('click', () => void pipeline.cancel())
    container.querySelector('#qpRetryBtn')?.addEventListener('click', () => void pipeline.start())
    container.querySelector('#qpOpenWizardBtn')?.addEventListener('click', () => void ctx.switchAppMode('wizard'))
    container.querySelector('#qpDismissErrBtn')?.addEventListener('click', () => pipeline.dismissError())

    container.querySelectorAll<HTMLButtonElement>('[data-qp-arabic]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const nextMode = normalizeArabicMode(btn.dataset.qpArabic)
        void applyArabicMod(nextMode)
      })
    })
    container.querySelectorAll<HTMLButtonElement>('[data-qp-input]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const raw = btn.dataset.qpInput
        const mode: InputMode = raw === 'playstation' || raw === 'xbox' ? raw : 'mnk'
        void applyInputMode(mode)
      })
    })
    container.querySelector<HTMLSelectElement>('#qpTierSelect')?.addEventListener('change', (e) => {
      const val = (e.currentTarget as HTMLSelectElement).value
      if (val && val !== 'custom') void applyQuickTier(val)
    })
    container.querySelector<HTMLSelectElement>('#qpFgSelect')?.addEventListener('change', async (e) => {
      const val = (e.currentTarget as HTMLSelectElement).value
      try {
        const meta = lmbState?.settings.find(
          (s) => s.key === 'fg_multiplier' || s.id === 'graphics.fg_multiplier' || s.key === 'frame_generation',
        )
        const patches: LmbValuePatch[] = [
          { section: meta?.section ?? 'graphics', key: meta?.key ?? 'fg_multiplier', value: val },
        ]
        lmbState = await invoke<LmbStateDto>('lmb_set_values', { patches })
        const preset = normalizePresetId(lmbState.activePreset)
        ctx.setConfig({
          ...ctx.config,
          autoTuneMode: preset as Config['autoTuneMode'],
          hardwareTier: preset === 'custom' ? '' : preset,
        })
        await ctx.saveConfig().catch(() => undefined)
        patchPresetChip()
        rebuildSelectOptions()
        showToast(
          getLang() === 'ar'
            ? `توليد الإطارات: ${frameGenLabel(val, hw, currentFgBackend(), true, currentPipelineFgBackend())}`
            : `Frame Generation: ${frameGenLabel(val, hw, currentFgBackend(), false, currentPipelineFgBackend())}`,
        )
      } catch (err) {
        showToast(String(err), true)
      }
    })
    container.querySelector<HTMLSelectElement>('#qpResSelect')?.addEventListener('change', async (e) => {
      const val = (e.currentTarget as HTMLSelectElement).value
      try {
        const patches: LmbValuePatch[] = [{ section: 'display', key: 'resolution', value: val }]
        lmbState = await invoke<LmbStateDto>('lmb_set_values', { patches })
        const preset = normalizePresetId(lmbState.activePreset)
        ctx.setConfig({
          ...ctx.config,
          autoTuneMode: preset as Config['autoTuneMode'],
          hardwareTier: preset === 'custom' ? '' : preset,
          launch: { ...ctx.config.launch, resolution: val },
        })
        await ctx.saveConfig().catch(() => undefined)
        patchPresetChip()
        showToast(getLang() === 'ar' ? `الدقة: ${val}` : `Resolution: ${val}`)
      } catch (err) {
        showToast(String(err), true)
      }
    })
    container.querySelector<HTMLInputElement>('#qpCleanModeCheck')?.addEventListener('change', async (e) => {
      const target = e.currentTarget as HTMLInputElement
      const off = target.checked
      const prev = cleanMode
      cleanMode = off
      try {
        await invoke('mods_set_all_off', { config: ctx.config, off })
        showToast(
          getLang() === 'ar'
            ? off ? 'تم تفعيل وضع الأداء النظيف.' : 'تم السماح بتشغيل المودات.'
            : off ? 'Clean Performance Mode ON.' : 'Mods enabled.',
        )
      } catch (err) {
        cleanMode = prev
        target.checked = prev
        showToast(String(err), true)
      }
    })
  }

  const patchSlots = () => {
    if (disposed) return
    const isAr = getLang() === 'ar'
    if (mountedLang !== getLang()) {
      renderShell()
      return
    }
    lastRenderedPrepMode =
      pipelineState.phase === 'idle' ? 'dock' : pipelineState.phase === 'error' ? 'error' : 'active'
    const bottomSlot = container.querySelector<HTMLElement>('#qpBottomSlot')
    if (bottomSlot) bottomSlot.innerHTML = renderBottomHtml(isAr)
    const drawerSlot = container.querySelector<HTMLElement>('#qpDrawerSlot')
    if (drawerSlot) drawerSlot.innerHTML = renderDrawerHtml(isAr)
    const center = container.querySelector<HTMLElement>('.qp-center')
    if (center) {
      center.style.opacity = drawerOpen ? '0' : ''
      center.style.pointerEvents = drawerOpen ? 'none' : ''
    }
    bindSlotHandlers()
  }

  const renderShell = () => {
    if (disposed) return
    const lang = getLang()
    const isAr = lang === 'ar'
    mountedLang = lang
    const tierLabel = currentTierLabel(isAr)
    lastRenderedPrepMode =
      pipelineState.phase === 'idle' ? 'dock' : pipelineState.phase === 'error' ? 'error' : 'active'

    container.innerHTML = `
      <div class="qp-shell" dir="${isAr ? 'rtl' : 'ltr'}">
        <img class="qp-bg" src="${heroUrl}" alt="" aria-hidden="true" />
        <div class="qp-scrim" aria-hidden="true"></div>

        <header class="qp-topbar" data-tauri-drag-region>
          <div class="qp-brand" data-tauri-drag-region>
            <img src="${logoUrl}" alt="" aria-hidden="true" />
            <span class="qp-brand-name" data-tauri-drag-region>Grand Theft Auto VI</span>
            <span class="qp-chip">${bdi('DukkanGames')}</span>
            <button type="button" class="qp-tier-chip" id="qpTierChipBtn" title="${isAr ? 'تغيير مستوى الأداء' : 'Change optimization tier'}">${isAr ? formatBidiTokens(tierLabel) : esc(tierLabel)}</button>
          </div>
          <div class="qp-win-btns">
            <button type="button" class="qp-icon-btn" id="qpDiscordBtn" title="${esc(tText('ovh.quickPlay.discordTooltip'))}" aria-label="Discord">${ICON_DISCORD}</button>
            ${renderUpdateButtonHtml('qpUpdateBtn', true)}
            <button type="button" class="qp-sub-btn" id="qpLangBtn" style="height:28px;font-size:11px;padding:0 9px;">${isAr ? 'English' : 'العربية'}</button>
            <div class="win-controls">
              <button type="button" class="win-btn" id="qpWinMin" aria-label="${isAr ? 'تصغير' : 'Minimize'}">${ICON_MIN}</button>
              <button type="button" class="win-btn close" id="qpWinClose" aria-label="${isAr ? 'إغلاق' : 'Close'}">${ICON_CLOSE}</button>
            </div>
          </div>
        </header>

        ${toast ? `<div class="qp-toast${toastIsErr ? ' is-err' : ''}" role="status">${esc(toast)}</div>` : ''}

        <div class="qp-center">
          <h1 class="qp-hero-title">${isAr ? 'جاهز للعب؟' : 'Vice City Awaits'}</h1>
          <p class="qp-hero-sub">${
            isAr
              ? 'اختر اللغة وطريقة التحكم واضغط تشغيل — كل شيء مضبوط تلقائياً.'
              : 'Pick your language and controls, then hit Play — tuned for your PC.'
          }</p>
        </div>

        <div id="qpBottomSlot">${renderBottomHtml(isAr)}</div>
        <div id="qpDrawerSlot">${renderDrawerHtml(isAr)}</div>
      </div>
    `

    bindUpdateButtons(container)
    container.querySelector('#qpDiscordBtn')?.addEventListener('click', () => {
      void invoke('open_external_url', { url: DISCORD_URL }).catch(() => undefined)
    })
    container.querySelector('#qpLangBtn')?.addEventListener('click', () => {
      void applyLanguage(isAr ? 'en' : 'ar')
    })
    container.querySelector('#qpTierChipBtn')?.addEventListener('click', () => {
      drawerOpen = !drawerOpen
      patchSlots()
    })
    container.querySelector('#qpWinMin')?.addEventListener('click', () => void getWin()?.minimize())
    container.querySelector('#qpWinClose')?.addEventListener('click', () => void getWin()?.close())
    bindSlotHandlers()
  }

  const unsubProcess = ctx.onProcessChange((running, kind) => {
    if (disposed) return
    applyProcessState(running, kind)
  })
  window.addEventListener('keydown', onKeyDown)
  window.addEventListener('focus', onWindowFocus)
  window.addEventListener('blur', onWindowBlur)
  startGamepadLoop()
  renderShell()
  const unsubPipeline = pipeline.subscribe((next) => {
    const prevMode = lastRenderedPrepMode
    pipelineState = next
    if (disposed) return
    const nextMode: 'dock' | 'active' | 'error' =
      next.phase === 'idle' ? 'dock' : next.phase === 'error' ? 'error' : 'active'
    if (prevMode === 'active' && nextMode === 'active') {
      patchPrepOverlay()
      return
    }
    patchSlots()
  })

  void (async () => {
    const [lmbRes, modsRes, procRes, hwRes] = await Promise.allSettled([
      invoke<LmbStateDto>('lmb_get_state'),
      invoke<ModListBrief>('mods_list', { config: ctx.config }),
      ctx.syncProcessState(),
      invoke<Hardware>('hardware_info'),
    ])
    if (disposed) return
    if (hwRes.status === 'fulfilled' && hwRes.value) hw = hwRes.value
    if (lmbRes.status === 'fulfilled' && lmbRes.value) {
      lmbState = lmbRes.value
      recommendedTier = normalizePresetId(lmbRes.value.recommendedPreset)
    }
    if (modsRes.status === 'fulfilled' && typeof modsRes.value?.allOff === 'boolean') {
      cleanMode = modsRes.value.allOff
    }
    if (procRes.status === 'fulfilled' && procRes.value) {
      applyProcessState(procRes.value.active, procRes.value.kind)
    }
    patchHydratedFields()
  })()

  return () => {
    disposed = true
    if (unlistenArabic) {
      unlistenArabic()
      unlistenArabic = null
    }
    unsubProcess()
    unsubPipeline()
    window.removeEventListener('keydown', onKeyDown)
    window.removeEventListener('focus', onWindowFocus)
    window.removeEventListener('blur', onWindowBlur)
    if (rafId) window.cancelAnimationFrame(rafId)
    if (toastTimer !== null) window.clearTimeout(toastTimer)
  }
}
