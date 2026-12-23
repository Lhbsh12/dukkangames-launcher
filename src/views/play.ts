import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import heroUrl from '../assets/gta-vi-hero.webp'
import { arabicFontOptions } from '../controls'
import { getLang } from '../i18n/index'
import { createLaunchPipeline, formatElapsed, IDLE_PIPELINE_STATE, type LaunchPipelineState } from '../launch-pipeline'
import { mountMigrationView } from './migration'
import type {
  ActivationStatus,
  ArabicFont,
  ArabicMode,
  ArabicModStatus,
  ArabicProgress,
  InputMode,
  LmbPresetId,
  LmbStateDto,
  MigrationStatus,
  ShellViewContext,
  SteamShortcutResult,
  SteamStatus,
} from '../types'

interface ModRowLite {
  enabled: boolean
  managedBy: string | null
}

interface ModListLite {
  allOff: boolean
  envOff: boolean
  mods: ModRowLite[]
}

const esc = (v: string) =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string) => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const WHATSAPP_URL = 'https://wa.me/962776473265'
const DISCORD_URL = 'https://discord.gg/qaqUWy6CqY'
const WHATS_NEW_KEY = 'dukkan.whatsNew.v3.seen'

const WHATSAPP_SVG = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M12.04 2C6.58 2 2.13 6.45 2.13 11.91c0 1.75.46 3.45 1.32 4.95L2.05 22l5.25-1.38c1.45.79 3.08 1.21 4.74 1.21 5.46 0 9.91-4.45 9.91-9.91 0-2.65-1.03-5.14-2.9-7.01A9.816 9.816 0 0 0 12.04 2zm0 18.15c-1.48 0-2.93-.4-4.2-1.15l-.3-.18-3.12.82.83-3.04-.2-.31a8.264 8.264 0 0 1-1.26-4.38c0-4.54 3.7-8.24 8.24-8.24 2.2 0 4.27.86 5.82 2.42a8.183 8.183 0 0 1 2.41 5.83c.02 4.54-3.68 8.23-8.22 8.23zm4.52-6.16c-.25-.12-1.47-.72-1.69-.81-.23-.08-.39-.12-.56.12-.17.25-.64.81-.78.97-.14.17-.29.19-.54.06-.25-.12-1.05-.39-1.99-1.23-.74-.66-1.23-1.47-1.38-1.72-.14-.25-.02-.38.11-.51.11-.11.25-.29.37-.43.12-.14.17-.25.25-.41.08-.17.04-.31-.02-.43-.06-.12-.56-1.34-.76-1.84-.2-.48-.41-.42-.56-.43h-.48c-.17 0-.43.06-.66.31-.22.25-.86.85-.86 2.07 0 1.22.89 2.4 1.01 2.56.12.17 1.75 2.67 4.23 3.74.59.26 1.05.41 1.41.52.59.19 1.13.16 1.56.1.48-.07 1.47-.6 1.67-1.18.21-.58.21-1.07.14-1.18-.07-.1-.22-.16-.47-.28z"/></svg>`
const DISCORD_SVG = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M20.317 4.37a19.791 19.791 0 0 0-4.885-1.515.074.074 0 0 0-.079.037c-.21.375-.444.864-.608 1.25a18.27 18.27 0 0 0-5.487 0 12.64 12.64 0 0 0-.617-1.25.077.077 0 0 0-.079-.037A19.736 19.736 0 0 0 3.677 4.37a.07.07 0 0 0-.032.027C.533 9.046-.32 13.58.099 18.057a.082.082 0 0 0 .031.057 19.9 19.9 0 0 0 5.993 3.03.078.078 0 0 0 .084-.028c.462-.63.874-1.295 1.226-1.994a.076.076 0 0 0-.041-.106 13.107 13.107 0 0 1-1.872-.892.077.077 0 0 1-.008-.128 10.2 10.2 0 0 0 .372-.292.074.074 0 0 1 .077-.01c3.928 1.793 8.18 1.793 12.062 0a.074.074 0 0 1 .078.01c.12.098.246.198.373.292a.077.077 0 0 1-.006.127 12.299 12.299 0 0 1-1.873.892.077.077 0 0 0-.041.107c.36.698.772 1.362 1.225 1.993a.076.076 0 0 0 .084.028 19.839 19.839 0 0 0 6.002-3.03.077.077 0 0 0 .032-.054c.5-5.177-.838-9.674-3.549-13.66a.061.061 0 0 0-.031-.028zM8.02 15.33c-1.183 0-2.157-1.085-2.157-2.419 0-1.333.956-2.419 2.157-2.419 1.21 0 2.176 1.096 2.157 2.42 0 1.333-.956 2.418-2.157 2.418zm7.975 0c-1.183 0-2.157-1.085-2.157-2.419 0-1.333.955-2.419 2.157-2.419 1.21 0 2.176 1.096 2.157 2.42 0 1.333-.946 2.418-2.157 2.418z"/></svg>`

const PLAY_ICON_SVG = `<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5.5v13l11-6.5z"/></svg>`
const STOP_ICON_SVG = `<svg width="13" height="13" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2"/></svg>`

const TIER_LABELS: Record<LmbPresetId, { en: string; ar: string }> = {
  ultra_low_6gb: { en: 'Ultra-Low · 6 GB · 40 FPS · FG 2x · 1080p', ar: `منخفض جداً · ${bdi('6 GB · 40 FPS · FG 2x · 1080p')}` },
  low_spec_8gb: { en: 'Low-Spec · 8 GB', ar: `مواصفات اقتصادية · ${bdi('8 GB')}` },
  series_s: { en: 'Xbox Series S', ar: bdi('Xbox Series S') },
  series_x: { en: 'Xbox Series X', ar: bdi('Xbox Series X') },
  ps5_pro: { en: 'PS5 Pro', ar: bdi('PS5 Pro') },
  high_end_pc: { en: 'High-End PC', ar: 'حاسوب فائق' },
  custom: { en: 'Custom (Manual)', ar: 'مخصص (يدوي)' },
}

function tierDisplayName(
  tierId: string | undefined,
  isCustom: boolean,
  isAr: boolean,
  lmbState: LmbStateDto | null,
): string {
  const norm = (tierId ?? '').trim().toLowerCase()
  if (isCustom || norm === 'custom') return isAr ? TIER_LABELS.custom.ar : TIER_LABELS.custom.en
  if (!norm) return isAr ? 'ضبط تلقائي ذكي' : 'Smart Auto-Tune'
  const entry = TIER_LABELS[norm as LmbPresetId]
  if (entry) return isAr ? entry.ar : entry.en
  const dtoPreset = lmbState?.presets?.find((p) => p.id.toLowerCase() === norm)
  if (dtoPreset) return esc(dtoPreset.label)
  return esc(tierId ?? '')
}

function inputSavedText(mode: InputMode, isAr: boolean): string {
  if (mode === 'playstation') {
    return isAr ? 'تم حفظ يد PlayStation.' : 'PlayStation Controller saved.'
  }
  if (mode === 'xbox') {
    return isAr ? 'تم حفظ يد Xbox.' : 'Xbox Controller saved.'
  }
  return isAr ? 'تم حفظ الكيبورد والماوس.' : 'Keyboard & Mouse saved.'
}

export function mountPlayView(container: HTMLElement, ctx: ShellViewContext): () => void {
  let disposed = false
  let busy = false
  let noticeMsg = ''
  let errorMsg = ''

  let modList: ModListLite | null = null
  let modsLoaded = false
  let steamStatus: SteamStatus | null = null
  let activation: ActivationStatus | null = null
  let lmbState: LmbStateDto | null = null
  let migrationStatus: MigrationStatus | null = null
  let cleanupMigration: (() => void) | null = null
  let pipelineState: LaunchPipelineState = { ...IDLE_PIPELINE_STATE }
  let mountedLang: 'en' | 'ar' | null = null
  let wasRunning = ctx.isRunning()
  let lastExitAt = 0
  let inputSavedMsg = ''
  let arabicProgressMsg = ''
  let arabicUnlisten: UnlistenFn | null = null
  let whatsNewOpen = false
  let openWhatsNewOnce = false

  try {
    if (sessionStorage.getItem('dukkan.openWhatsNewOnce') === '1') {
      sessionStorage.removeItem('dukkan.openWhatsNewOnce')
      openWhatsNewOnce = true
      whatsNewOpen = true
    }
  } catch {
    // ignore storage errors
  }

  const dismissWhatsNew = () => {
    try {
      localStorage.setItem(WHATS_NEW_KEY, '1')
    } catch {
      // ignore storage errors
    }
    whatsNewOpen = false
    patchWhatsNew()
  }

  const openWhatsNew = () => {
    whatsNewOpen = true
    patchWhatsNew()
  }

  const patchWhatsNew = () => {
    const modal = container.querySelector<HTMLElement>('#playWhatsNewModal')
    if (!modal) return
    modal.classList.toggle('is-open', whatsNewOpen)
  }

  const mountMigrationSlot = () => {
    const slot = container.querySelector<HTMLElement>('#playMigrationSlot')
    if (!slot) return
    if (cleanupMigration) {
      cleanupMigration()
      cleanupMigration = null
    }
    if (migrationStatus?.detected) {
      cleanupMigration = mountMigrationView(slot, { config: ctx.config, initialStatus: migrationStatus })
    } else {
      slot.innerHTML = ''
    }
  }

  const pipeline = createLaunchPipeline(ctx, (next) => {
    pipelineState = next
    if (!disposed) patchUI()
  })

  const loadLiveStatus = async () => {
    const [modsRes, steamRes, actRes, lmbRes, migRes] = await Promise.allSettled([
      invoke<ModListLite>('mods_list', { config: ctx.config }),
      invoke<SteamStatus>('steam_status'),
      invoke<ActivationStatus>('activation_status'),
      invoke<LmbStateDto>('lmb_get_state'),
      invoke<MigrationStatus>('migration_status'),
    ])
    if (disposed) return
    if (modsRes.status === 'fulfilled') modList = modsRes.value
    modsLoaded = true
    if (steamRes.status === 'fulfilled') steamStatus = steamRes.value
    if (actRes.status === 'fulfilled') activation = actRes.value
    if (lmbRes.status === 'fulfilled') lmbState = lmbRes.value
    if (migRes.status === 'fulfilled' && migRes.value) {
      migrationStatus = migRes.value
      mountMigrationSlot()
      if (!openWhatsNewOnce && migRes.value.detected) {
        try {
          if (!localStorage.getItem(WHATS_NEW_KEY)) {
            whatsNewOpen = true
          }
        } catch {
          // ignore storage errors
        }
      }
    }
    patchUI()
  }

  const patchPipelineSlot = (isAr: boolean) => {
    const slot = container.querySelector<HTMLElement>('#playPipelineSlot')
    if (!slot) return
    const ps = pipelineState

    if (ps.phase === 'idle') {
      if (slot.dataset.pipeMode !== 'idle') {
        slot.dataset.pipeMode = 'idle'
        slot.innerHTML = ''
      }
      return
    }

    if (ps.phase === 'error') {
      const modeKey = `error:${ps.needsWizard ? 'wiz' : 'retry'}`
      if (slot.dataset.pipeMode !== modeKey) {
        slot.dataset.pipeMode = modeKey
        slot.innerHTML = `
          <div class="vc-banner is-danger" style="margin-top:8px;display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:10px;">
            <div>
              <strong id="playPipeErrTitle"></strong>
              <div id="playPipeErrDetail" style="font-size:12px;opacity:0.9;margin-top:2px;"></div>
            </div>
            <div style="display:flex;gap:8px;flex-wrap:wrap;">
              ${ps.needsWizard ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="playOpenWizardBtn">${esc(isAr ? 'فتح معالج الإعداد' : 'Open Setup Wizard')}</button>` : `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="playRetryPipeBtn">${esc(isAr ? 'إعادة المحاولة' : 'Retry')}</button>`}
            </div>
          </div>`
        slot.querySelector('#playOpenWizardBtn')?.addEventListener('click', () => void ctx.switchAppMode('wizard'))
        slot.querySelector('#playRetryPipeBtn')?.addEventListener('click', () => void pipeline.start())
      }
      const errTitle = slot.querySelector('#playPipeErrTitle')
      const errDetail = slot.querySelector('#playPipeErrDetail')
      if (errTitle) errTitle.textContent = ps.title
      if (errDetail) errDetail.textContent = ps.detail
      return
    }

    const stages = isAr
      ? ['الحزم الأساسية', 'تجهيز المظللات', 'تشغيل اللعبة']
      : ['Runtimes & Drivers', 'Preparing Shaders', 'Launching GTA VI']
    const pct = ps.percent !== null ? ps.percent : 32
    const counter =
      ps.done !== null && ps.total !== null && ps.total > 0
        ? `${ps.done.toLocaleString()} / ${ps.total.toLocaleString()}`
        : ''
    const counterText = counter
      ? `${pct}% · ${counter}`
      : ps.percent !== null
        ? `${pct}%`
        : formatElapsed(ps.elapsedSec)

    if (slot.dataset.pipeMode !== 'active') {
      slot.dataset.pipeMode = 'active'
      slot.innerHTML = `
        <div style="margin-top:6px;padding:7px 11px;border-radius:10px;background:rgba(7,11,24,0.9);border:1px solid rgba(255,77,148,0.45);display:flex;align-items:center;gap:10px;max-width:620px;flex-wrap:nowrap;">
          <strong id="playPipeTitle" style="font-size:12px;white-space:nowrap;"></strong>
          <span style="font-size:11px;color:#38bdf8;font-weight:700;white-space:nowrap;"><bdi dir="ltr" class="ltr-isolate" id="playPipeCounter"></bdi></span>
          <div class="vc-progress-track" style="flex:1;min-width:80px;"><div class="vc-progress-fill" id="playPipeFill" style="width:${pct}%"></div></div>
          <span id="playPipeDetail" style="font-size:11px;color:#cbd5e1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:160px;"></span>
          <span id="playPipeElapsedWrap" style="display:none;font-size:11px;white-space:nowrap;"><bdi dir="ltr" class="ltr-isolate" id="playPipeElapsed"></bdi></span>
          <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="playCancelPipeBtn" style="display:none;padding:3px 8px;font-size:11px;">${esc(isAr ? 'إلغاء' : 'Cancel')}</button>
        </div>`
      slot.querySelector('#playCancelPipeBtn')?.addEventListener('click', () => void pipeline.cancel())
    }

    const titleEl = slot.querySelector('#playPipeTitle')
    if (titleEl) titleEl.textContent = ps.title
    const counterEl = slot.querySelector('#playPipeCounter')
    if (counterEl) counterEl.textContent = counterText
    const fillEl = slot.querySelector<HTMLElement>('#playPipeFill')
    if (fillEl) fillEl.style.width = `${pct}%`
    const detailEl = slot.querySelector('#playPipeDetail')
    if (detailEl) detailEl.textContent = ps.detail
    const elapsedWrap = slot.querySelector<HTMLElement>('#playPipeElapsedWrap')
    const elapsedEl = slot.querySelector('#playPipeElapsed')
    if (elapsedWrap && elapsedEl) {
      elapsedWrap.style.display = ps.elapsedSec > 0 ? '' : 'none'
      elapsedEl.textContent = ps.elapsedSec > 0 ? formatElapsed(ps.elapsedSec) : ''
    }
    const cancelBtn = slot.querySelector<HTMLButtonElement>('#playCancelPipeBtn')
    if (cancelBtn) cancelBtn.style.display = ps.canCancel ? '' : 'none'

    slot.querySelectorAll<HTMLElement>('[data-pipe-stage]').forEach((badge) => {
      const step = Number(badge.dataset.pipeStage)
      const label = stages[step - 1] ?? ''
      badge.className = `vc-badge ${step < ps.stageIndex ? 'vc-badge-ok' : step === ps.stageIndex ? 'vc-badge-accent' : 'vc-badge-muted'}`
      badge.textContent = `${step < ps.stageIndex ? '✓ ' : `${step}. `}${label}`
    })
  }

  const patchUI = () => {
    if (disposed) return
    const currentLang = getLang()
    if (mountedLang !== currentLang) {
      renderShell()
      return
    }
    const isAr = currentLang === 'ar'
    const running = ctx.isRunning()
    const pipeBusy = pipelineState.phase !== 'idle' && pipelineState.phase !== 'error'
    const needsSetup = !ctx.config.paths.gameDir || !ctx.config.onboardingCompleted
    const currentInput: InputMode = ctx.config.launch.inputMode ?? 'mnk'
    const activeTier = (lmbState?.activePreset || lmbState?.recommendedPreset || ctx.config.hardwareTier || ctx.config.autoTuneMode || '').trim()
    const isCustomTune = lmbState
      ? activeTier.toLowerCase() === 'custom'
      : activeTier.toLowerCase() === 'custom' || (ctx.config.autoTuneMode ?? '').toLowerCase() === 'custom'

    const statusText = running
      ? isAr ? 'اللعبة قيد التشغيل الآن' : 'Game Running'
      : pipeBusy
        ? pipelineState.title
        : needsSetup
          ? isAr ? 'يلزم الإعداد الأولي قبل اللعب' : 'First-Time Setup Needed'
          : isAr ? 'جاهز للعب' : 'Ready to Play'

    const statusBadgeCls = running
      ? 'vc-badge-ok'
      : pipeBusy
        ? 'vc-badge-accent'
        : needsSetup
          ? 'vc-badge-warn'
          : 'vc-badge-accent'

    const statusBadge = container.querySelector<HTMLElement>('#playStatusBadge')
    if (statusBadge) {
      statusBadge.className = `vc-badge ${statusBadgeCls}`
      statusBadge.textContent = statusText
    }

    const primaryBtn = container.querySelector<HTMLButtonElement>('#playPrimaryBtn')
    if (primaryBtn) {
      primaryBtn.dataset.btnAction = running ? 'stop' : 'play'
      primaryBtn.className = `vc-btn ${running ? 'vc-btn-stop' : 'vc-btn-play'}`
      primaryBtn.disabled = busy || pipeBusy
      primaryBtn.innerHTML = running
        ? `${STOP_ICON_SVG}<span>${esc(isAr ? 'إيقاف اللعبة' : 'STOP GAME')}</span>`
        : pipeBusy
          ? `<span>${esc(isAr ? 'جارٍ التجهيز…' : 'Preparing…')}</span>`
          : `${PLAY_ICON_SVG}<span>${esc(isAr ? 'العب GTA VI' : 'PLAY GTA VI')}</span>`
    }

    const pinDesktopBtn = container.querySelector<HTMLButtonElement>('#playPinDesktopBtn')
    if (pinDesktopBtn) pinDesktopBtn.disabled = busy
    const openSavesBtn = container.querySelector<HTMLButtonElement>('#playOpenSavesBtn')
    if (openSavesBtn) openSavesBtn.disabled = busy

    const currentArabicMode: ArabicMode = ctx.config.arabicMode ?? 'off'
    const currentArabicFont: ArabicFont = ctx.config.arabicFont ?? 'ibm_plex'

    container.querySelectorAll<HTMLButtonElement>('[data-play-arabic-mode]').forEach((btn) => {
      btn.classList.toggle('is-active', btn.dataset.playArabicMode === currentArabicMode)
      btn.disabled = busy || pipeBusy
    })

    const fontSelect = container.querySelector<HTMLSelectElement>('#playArabicFontSelect')
    if (fontSelect) {
      fontSelect.value = currentArabicFont
      fontSelect.disabled = busy || pipeBusy || currentArabicMode === 'off'
    }

    const arabicProgEl = container.querySelector<HTMLElement>('#playArabicProgress')
    if (arabicProgEl) {
      arabicProgEl.textContent = arabicProgressMsg
      arabicProgEl.style.display = arabicProgressMsg ? '' : 'none'
    }

    container.querySelectorAll<HTMLButtonElement>('[data-play-input]').forEach((btn) => {
      btn.classList.toggle('is-active', btn.dataset.playInput === currentInput)
      btn.disabled = busy || pipeBusy
    })

    const inputSavedSlot = container.querySelector<HTMLElement>('#playInputSavedSlot')
    if (inputSavedSlot) {
      inputSavedSlot.textContent = inputSavedMsg
      inputSavedSlot.style.visibility = inputSavedMsg ? 'visible' : 'hidden'
    }

    const toastHost = container.querySelector<HTMLElement>('#playToastHost')
    if (toastHost) {
      const items: string[] = []
      if (errorMsg) {
        items.push(`<div class="vc-toast is-danger" role="alert"><bdi dir="auto">${esc(errorMsg)}</bdi></div>`)
      }
      if (noticeMsg) {
        items.push(`<div class="vc-toast is-ok" role="status">${esc(noticeMsg)}</div>`)
      }
      toastHost.innerHTML = items.join('')
    }

    const tuneBadge = container.querySelector<HTMLElement>('#playTuneBadge')
    if (tuneBadge) {
      tuneBadge.className = `vc-badge ${isCustomTune ? 'vc-badge-warn' : 'vc-badge-accent'}`
      tuneBadge.textContent = isCustomTune ? (isAr ? 'مخصص' : 'Custom') : (isAr ? 'ذكي' : 'Smart Auto')
    }
    const tuneDesc = container.querySelector<HTMLElement>('#playTuneDesc')
    if (tuneDesc) {
      tuneDesc.innerHTML = tierDisplayName(activeTier, isCustomTune, isAr, lmbState)
    }

    const activeModCount = modList && !modList.allOff && !modList.envOff
      ? modList.mods.filter((m) => m.enabled && m.managedBy === null).length
      : 0
    const modsSummaryText = !modsLoaded
      ? isAr ? 'جارٍ الفحص…' : 'Checking…'
      : !modList || modList.allOff || modList.envOff || activeModCount === 0
        ? isAr ? 'الوضع النظيف (بدون عبء إضافي)' : 'Clean Mode (Zero Overhead)'
        : isAr ? `${activeModCount} مودات مفعّلة` : `${activeModCount} Active Mods`

    const modsBadge = container.querySelector<HTMLElement>('#playModsBadge')
    if (modsBadge) {
      modsBadge.className = `vc-badge ${activeModCount === 0 ? 'vc-badge-ok' : 'vc-badge-warn'}`
      modsBadge.textContent = activeModCount === 0 ? (isAr ? 'نظيف' : 'Clean') : `${activeModCount}`
    }
    const modsDesc = container.querySelector<HTMLElement>('#playModsDesc')
    if (modsDesc) modsDesc.textContent = modsSummaryText

    const steamBadge = container.querySelector<HTMLElement>('#playSteamBadge')
    if (steamBadge) {
      steamBadge.className = `vc-badge ${steamStatus?.installed ? 'vc-badge-ok' : 'vc-badge-warn'}`
      steamBadge.textContent = steamStatus?.installed
        ? (isAr ? 'مثبّت' : 'Steam')
        : (isAr ? 'غير مثبت' : 'Not Found')
    }
    const steamToggle = container.querySelector<HTMLInputElement>('#playSteamToggle')
    if (steamToggle) {
      steamToggle.checked = Boolean(steamStatus?.added)
      steamToggle.disabled = busy || !steamStatus?.installed
    }
    const steamToggleLabel = container.querySelector<HTMLElement>('#playSteamToggleLabel')
    if (steamToggleLabel) {
      steamToggleLabel.style.opacity = !steamStatus?.installed ? '0.55' : ''
      steamToggleLabel.style.cursor = !steamStatus?.installed ? 'not-allowed' : ''
    }

    const activationText = !activation
      ? isAr ? 'جارٍ التحقق…' : 'Checking…'
      : activation.valid
        ? isAr ? 'مفعّل · الإيصال موثّق' : 'Activated · Receipt Verified'
        : isAr ? 'يتطلب التفعيل' : 'Activation Required'
    const actBadge = container.querySelector<HTMLElement>('#playActBadge')
    if (actBadge) {
      actBadge.className = `vc-badge ${activation?.valid ? 'vc-badge-ok' : 'vc-badge-warn'}`
      actBadge.textContent = activation?.valid ? (isAr ? 'موثّق' : 'Verified') : (isAr ? 'تحقق' : 'Check')
    }
    const actDesc = container.querySelector<HTMLElement>('#playActDesc')
    if (actDesc) actDesc.textContent = activationText

    patchPipelineSlot(isAr)
    patchWhatsNew()
  }

  const renderShell = () => {
    if (disposed) return
    const isAr = getLang() === 'ar'
    mountedLang = isAr ? 'ar' : 'en'

    container.innerHTML = `
      <div class="vc-play-view" dir="${isAr ? 'rtl' : 'ltr'}" style="display:flex;flex-direction:column;gap:8px;">
        <section class="vc-hero" aria-label="${esc(isAr ? 'الواجهة الرئيسية للعبة' : 'Game hero banner')}" style="position:relative;min-height:164px;">
          <img class="vc-hero-bg" src="${heroUrl}" alt="Grand Theft Auto VI" />
          <div class="vc-hero-scrim"></div>
          <div class="vc-hero-content" style="padding:12px 18px;">
            <div style="display:flex;flex-wrap:wrap;align-items:center;gap:6px;">
              <span class="vc-badge vc-badge-accent">${bdi('Grand Theft Auto VI · PC')}</span>
              <span class="vc-badge vc-badge-accent" id="playStatusBadge"></span>
            </div>
            <h1 style="margin:3px 0 2px;font-size:clamp(1.35rem,2.4vw,1.85rem);font-weight:800;line-height:1.1;">
              ${esc(isAr ? 'أهلاً بك في فايس سيتي' : 'Welcome to Vice City')}
            </h1>
            <p style="margin:0 0 8px;color:var(--fg-muted,#dbe4f3);max-width:540px;font-size:0.84rem;line-height:1.3;">
              ${esc(isAr ? 'مضبوطة تلقائياً لأفضل أداء وسلاسة على جهازك.' : 'Tuned automatically for smooth performance on your PC.')}
            </p>
            <div class="vc-hero-actions" style="display:flex;flex-wrap:wrap;align-items:center;gap:10px;">
              <button
                type="button"
                id="playPrimaryBtn"
                data-btn-action="play"
                class="vc-btn vc-btn-play"
                style="padding:8px 22px;font-size:0.95rem;font-weight:800;"
              ></button>
            </div>
            <div id="playPipelineSlot" data-pipe-mode="idle"></div>
          </div>
          <div class="vc-hero-socials" style="position:absolute;inset-inline-end:14px;bottom:14px;display:flex;align-items:center;gap:8px;z-index:3;">
            <button
              type="button"
              id="playWhatsappBtn"
              class="vc-social-btn"
              aria-label="${esc(isAr ? 'دعم واتساب' : 'WhatsApp Support')}"
              title="${esc(isAr ? 'دعم واتساب' : 'WhatsApp Support')}"
              style="width:36px;height:36px;display:inline-flex;align-items:center;justify-content:center;border-radius:10px;cursor:pointer;"
            >${WHATSAPP_SVG}</button>
            <button
              type="button"
              id="playDiscordBtn"
              class="vc-social-btn"
              aria-label="${esc(isAr ? 'سيرفر ديسكورد' : 'Discord Community')}"
              title="${esc(isAr ? 'سيرفر ديسكورد' : 'Discord Community')}"
              style="width:36px;height:36px;display:inline-flex;align-items:center;justify-content:center;border-radius:10px;cursor:pointer;"
            >${DISCORD_SVG}</button>
          </div>
        </section>

        <section class="vc-card" style="display:flex;flex-direction:column;gap:8px;padding:8px 12px;">
          <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;min-height:30px;">
            <span style="font-size:0.82rem;font-weight:700;color:var(--fg-muted,#9eb3d6);min-width:96px;">
              ${esc(isAr ? 'لغة اللعبة' : 'Game Language')}
            </span>
            <div class="vc-seg" role="group" aria-label="${esc(isAr ? 'لغة اللعبة' : 'Game language selection')}">
              <button type="button" class="vc-seg-btn" data-play-arabic-mode="off">English</button>
              <button type="button" class="vc-seg-btn" data-play-arabic-mode="subtitles">${esc(isAr ? 'ترجمة عربية' : 'AR Subtitles')}</button>
              <button type="button" class="vc-seg-btn" data-play-arabic-mode="full">${esc(isAr ? 'عربي كامل' : 'AR Full')}</button>
            </div>
            <label style="display:inline-flex;align-items:center;gap:6px;font-size:0.8rem;color:var(--fg-muted,#9eb3d6);">
              <span>${esc(isAr ? 'الخط' : 'Font')}</span>
              <select id="playArabicFontSelect" class="vc-select" style="padding:4px 8px;font-size:0.8rem;border-radius:8px;">
                ${arabicFontOptions.map((opt) => `<option value="${esc(opt.value)}">${esc(opt.label)}</option>`).join('')}
              </select>
            </label>
            <span id="playArabicProgress" style="font-size:0.78rem;color:#38bdf8;display:none;"></span>
          </div>

          <div style="display:flex;align-items:center;gap:8px;flex-wrap:nowrap;min-height:30px;">
            <span style="font-size:0.82rem;font-weight:700;color:var(--fg-muted,#9eb3d6);min-width:96px;">
              ${esc(isAr ? 'أسلوب التحكم' : 'Input')}
            </span>
            <div class="vc-seg" role="group" aria-label="${esc(isAr ? 'أسلوب التحكم' : 'Input mode')}">
              <button type="button" class="vc-seg-btn" data-play-input="mnk">
                ${esc(isAr ? 'كيبورد وماوس' : 'Keyboard & Mouse')}
              </button>
              <button type="button" class="vc-seg-btn" data-play-input="playstation">
                ${bdi('PlayStation')}
              </button>
              <button type="button" class="vc-seg-btn" data-play-input="xbox">
                ${bdi('Xbox')}
              </button>
            </div>
            <span
              class="play-input-saved-slot"
              id="playInputSavedSlot"
              aria-live="polite"
              style="margin-inline-start:auto;font-size:0.78rem;font-weight:700;color:#4ade80;height:20px;line-height:20px;white-space:nowrap;display:inline-block;visibility:hidden;"
            ></span>
          </div>
        </section>

        <div id="playMigrationSlot"></div>
        <div class="vc-toast-host" id="playToastHost" aria-live="polite"></div>

        <section class="vc-grid-2" aria-label="${esc(isAr ? 'بطاقات الحالة المباشرة' : 'Live status cards')}" style="gap:8px;">
          <article class="vc-card" style="display:flex;flex-direction:column;gap:6px;justify-content:space-between;padding:9px 12px;">
            <div>
              <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
                <h3 style="margin:0;font-size:0.95rem;">${esc(isAr ? 'تحسين الجهاز' : 'PC Optimization')}</h3>
                <span class="vc-badge vc-badge-accent" id="playTuneBadge"></span>
              </div>
              <p style="margin:4px 0 0;color:var(--fg-muted,#9eb3d6);font-size:0.85rem;" id="playTuneDesc"></p>
            </div>
            <div>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="playTuneGfxBtn">
                ${esc(isAr ? 'ضبط الرسوميات' : 'Tune Graphics')}
              </button>
            </div>
          </article>

          <article class="vc-card" style="display:flex;flex-direction:column;gap:6px;justify-content:space-between;padding:9px 12px;">
            <div>
              <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
                <h3 style="margin:0;font-size:0.95rem;">${esc(isAr ? 'المودات والأداء' : 'Mods & Performance')}</h3>
                <span class="vc-badge vc-badge-ok" id="playModsBadge"></span>
              </div>
              <p style="margin:4px 0 0;color:var(--fg-muted,#9eb3d6);font-size:0.85rem;" id="playModsDesc"></p>
            </div>
            <div>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="playManageModsBtn">
                ${esc(isAr ? 'إدارة المودات' : 'Manage Mods')}
              </button>
            </div>
          </article>

          <article class="vc-card" style="display:flex;flex-direction:column;gap:6px;justify-content:space-between;padding:9px 12px;">
            <div>
              <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
                <h3 style="margin:0;font-size:0.95rem;">${isAr ? `التشغيل السريع و ${bdi('Steam')}` : 'Quick Play & Steam'}</h3>
                <span class="vc-badge vc-badge-warn" id="playSteamBadge"></span>
              </div>
              <label class="vc-toggle" id="playSteamToggleLabel" style="margin-top:6px;">
                <input type="checkbox" id="playSteamToggle" />
                <span style="font-size:0.85rem;">${isAr ? `إضافة اختصار في مكتبة ${bdi('Steam')}` : 'Add shortcut to Steam Library'}</span>
              </label>
            </div>
            <div>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="playPinDesktopBtn">
                ${esc(isAr ? 'تثبيت أيقونة على سطح المكتب' : 'Pin Desktop Icon')}
              </button>
            </div>
          </article>

          <article class="vc-card" style="display:flex;flex-direction:column;gap:6px;justify-content:space-between;padding:9px 12px;">
            <div>
              <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
                <h3 style="margin:0;font-size:0.95rem;">${esc(isAr ? 'التخزينات والأمان' : 'Saves & Safety')}</h3>
                <span class="vc-badge vc-badge-warn" id="playActBadge"></span>
              </div>
              <p style="margin:4px 0 0;color:var(--fg-muted,#9eb3d6);font-size:0.85rem;" id="playActDesc"></p>
            </div>
            <div style="display:flex;flex-wrap:wrap;gap:8px;">
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="playOpenSavesBtn">
                ${esc(isAr ? 'فتح مجلد التخزينات' : 'Open Saves Folder')}
              </button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="playSystemBtn">
                ${esc(isAr ? 'النظام والتخزينات' : 'System & Saves')}
              </button>
            </div>
          </article>
        </section>

        <div
          id="playWhatsNewModal"
          class="vc-modal-backdrop${whatsNewOpen ? ' is-open' : ''}"
          role="dialog"
          aria-modal="true"
          aria-labelledby="playWhatsNewTitle"
        >
          <div
            class="vc-card"
            style="width:100%;max-width:540px;padding:18px 20px;display:flex;flex-direction:column;gap:12px;border:1px solid rgba(255,77,148,0.45);box-shadow:0 24px 60px rgba(0,0,0,0.55);"
          >
            <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
              <h2 id="playWhatsNewTitle" style="margin:0;font-size:1.15rem;font-weight:800;">
                ${isAr ? `ما الجديد في ${bdi('v3.0.3')}` : "What's New in v3.0.3"}
              </h2>
              <span class="vc-badge vc-badge-accent">${bdi('v3.0.3')}</span>
            </div>
            <ul style="margin:0;padding-inline-start:18px;display:flex;flex-direction:column;gap:6px;font-size:0.86rem;line-height:1.45;color:var(--fg-muted,#dbe4f3);">
              <li>${isAr ? `محرك ${bdi('v1.0.2')} النظيف المبني على ${bdi('lmb v0.8.1')} مع حماية التقطيع وتوزيع إضاءة رباعي تلقائي وتطابق أداء كامل في وضع الأداء النظيف.` : 'Clean Engine v1.0.2 on lmb v0.8.1 with stutter guard, automatic 4-way lighting split, and full Clean Mode performance parity.'}</li>
              <li>${isAr ? `ضبط محسن لبطاقات ${bdi('6 GB')} (${bdi('Ultra-Low · 6 GB')} مع ${bdi('XeSS FG 2x')} لـ ${bdi('RTX 20/30')} وخيارات ${bdi('Off/2x/3x/4x')} لـ ${bdi('RTX 40/50')}).` : 'Tuned 6 GB Ultra-Low preset (2304 MiB FG stream cap, XeSS FG 2x on RTX 20/30, hardware FG Off/2x/3x/4x on RTX 40/50).'}</li>
              <li>${isAr ? `تثبيت المشغّل في أي مكان تختاره بينما تُحفظ ملفات المحرك وكاش المظللات (${bdi('~6–8 GB')}) في مجلد ${bdi('DukkanGames Engine')} داخل مجلد ${bdi('GTA 6')} وخارج ${bdi('Game Files')}.` : 'Install the launcher anywhere while the engine & ~6–8 GB shader cache live cleanly in GTA 6\\DukkanGames Engine (outside Game Files).'}</li>
              <li>${isAr ? `رجوع فوري وآمن بضغطة واحدة إلى الإصدار السابق (${bdi('v0.8.x / v0.9.x')}) من تبويب النظام والحفظ مع حفظ تلقائي لتقدمك.` : 'Safe 1-click Rollback to your previous port (v0.8.x / v0.9.x) in System & Saves with automatic save backup.'}</li>
              <li>${isAr ? `قائمتا ${bdi('MangoMenu')} و ${bdi('VISE Menu')} مدمجتان دون إنترنت + تعريب مدمج وآمن (ترجمة فقط أو تعريب كامل).` : 'Offline built-in MangoMenu + VISE Menu (zero overhead when off) plus always-ready built-in Arabic (Subtitles / Full).'}</li>
              <li><strong>${esc(isAr ? 'تجميع المظللات (Shaders) إلزامي عند أول تشغيل ولا يمكن تخطيه.' : 'MANDATORY shader compilation on first launch (cannot be skipped).')}</strong></li>
            </ul>
            <div class="vc-banner is-ok" style="font-size:0.83rem;line-height:1.4;padding:8px 11px;">
              ${esc(isAr ? 'تم الحفاظ على ملفات الحفظ وإعدادات لوحة المفاتيح بأمان. عند أول تشغيل بعد التحديث سيتم تجميع المظللات تلقائياً لمرة واحدة لضمان أعلى ثبات.' : 'Your saves and keyboard bindings stay safe. First launch after updating compiles shaders automatically once for peak stability.')}
            </div>
            <div style="display:flex;justify-content:flex-end;">
              <button type="button" id="playWhatsNewCloseBtn" class="vc-btn vc-btn-primary vc-btn-sm">
                ${esc(isAr ? 'فهمت' : 'Got it')}
              </button>
            </div>
          </div>
        </div>
      </div>
    `

    container.querySelector('#playPrimaryBtn')?.addEventListener('click', (ev) => {
      if (busy || disposed) return
      const btn = ev.currentTarget as HTMLButtonElement
      const action = btn.dataset.btnAction
      void (async () => {
        errorMsg = ''
        noticeMsg = ''
        if (action === 'stop' || ctx.isRunning()) {
          busy = true
          patchUI()
          try {
            await ctx.stopGame()
          } catch (err) {
            errorMsg = String(err)
          } finally {
            await ctx.syncProcessState().catch(() => undefined)
            busy = false
            if (!disposed) patchUI()
          }
          return
        }
        if (action === 'play') {
          if (lastExitAt > 0 && performance.now() - lastExitAt < 800) {
            return
          }
          await pipeline.start()
        }
      })()
    })

    const openSocial = (url: string) => {
      void invoke('open_external_url', { url }).catch((err) => {
        errorMsg = String(err)
        if (!disposed) patchUI()
      })
    }

    container.querySelector('#playWhatsappBtn')?.addEventListener('click', () => openSocial(WHATSAPP_URL))
    container.querySelector('#playDiscordBtn')?.addEventListener('click', () => openSocial(DISCORD_URL))

    const applyArabicMod = (mode: ArabicMode, font: ArabicFont) => {
      if (busy || disposed) return
      void (async () => {
        busy = true
        errorMsg = ''
        noticeMsg = ''
        arabicProgressMsg = ''
        patchUI()
        try {
          const status = await invoke<ArabicModStatus>('set_arabic_mod', {
            larpExe: ctx.config.paths.larpExe,
            mode,
            font,
            downloadIfMissing: true,
          })
          const appliedMode = status?.activeMode ?? mode
          const appliedFont = status?.activeFont ?? font
          ctx.setConfig({ ...ctx.config, arabicMode: appliedMode, arabicFont: appliedFont })
          const isAr = getLang() === 'ar'
          if (appliedMode === 'off') {
            noticeMsg = isAr ? 'تم ضبط لغة اللعبة إلى الإنجليزية.' : 'Game language set to English.'
          } else if (appliedMode === 'subtitles') {
            noticeMsg = isAr ? 'تم تفعيل الترجمة العربية.' : 'Arabic Subtitles enabled.'
          } else {
            noticeMsg = isAr ? 'تم تفعيل التعريب الكامل.' : 'Full Arabic enabled.'
          }
        } catch (err) {
          errorMsg = String(err)
        } finally {
          arabicProgressMsg = ''
          busy = false
          if (!disposed) patchUI()
        }
      })()
    }

    container.querySelectorAll<HTMLButtonElement>('[data-play-arabic-mode]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = (btn.dataset.playArabicMode ?? 'off') as ArabicMode
        const font = (ctx.config.arabicFont ?? 'ibm_plex') as ArabicFont
        applyArabicMod(mode, font)
      })
    })

    container.querySelector<HTMLSelectElement>('#playArabicFontSelect')?.addEventListener('change', (ev) => {
      const font = (ev.currentTarget as HTMLSelectElement).value as ArabicFont
      const mode = (ctx.config.arabicMode ?? 'off') as ArabicMode
      if (mode === 'off') {
        ctx.setConfig({ ...ctx.config, arabicFont: font })
        return
      }
      applyArabicMod(mode, font)
    })

    container.querySelectorAll<HTMLButtonElement>('[data-play-input]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = (btn.dataset.playInput ?? 'mnk') as InputMode
        void (async () => {
          busy = true
          errorMsg = ''
          noticeMsg = ''
          inputSavedMsg = ''
          patchUI()
          try {
            ctx.setConfig({ ...ctx.config, launch: { ...ctx.config.launch, inputMode: mode } })
            await ctx.saveConfig()
            inputSavedMsg = inputSavedText(mode, getLang() === 'ar')
          } catch (err) {
            errorMsg = String(err)
          } finally {
            busy = false
            if (!disposed) patchUI()
          }
        })()
      })
    })

    const whatsNewModal = container.querySelector<HTMLElement>('#playWhatsNewModal')
    whatsNewModal?.addEventListener('click', (ev) => {
      if (ev.target === whatsNewModal) dismissWhatsNew()
    })
    container.querySelector('#playWhatsNewCloseBtn')?.addEventListener('click', dismissWhatsNew)

    container.querySelector('#playSteamToggle')?.addEventListener('change', (ev) => {
      const checked = (ev.target as HTMLInputElement).checked
      void (async () => {
        busy = true
        errorMsg = ''
        noticeMsg = ''
        patchUI()
        try {
          const res = await invoke<SteamShortcutResult>('steam_set_shortcut', {
            enabled: checked,
          })
          if (!res?.ok) {
            ;(ev.target as HTMLInputElement).checked = !checked
            errorMsg = res?.message || (getLang() === 'ar' ? 'تعذّر تحديث اختصار Steam.' : 'Could not update Steam shortcut.')
          } else {
            if (steamStatus) steamStatus = { ...steamStatus, added: res.added }
            noticeMsg = res.message
          }
        } catch (err) {
          errorMsg = String(err)
        } finally {
          busy = false
          if (!disposed) patchUI()
        }
      })()
    })

    container.querySelector('#playPinDesktopBtn')?.addEventListener('click', () => {
      void (async () => {
        busy = true
        errorMsg = ''
        noticeMsg = ''
        patchUI()
        try {
          await invoke<string[]>('create_gta_quickplay_shortcut')
          noticeMsg = getLang() === 'ar' ? 'تم تثبيت أيقونة سطح المكتب.' : 'Desktop icon pinned.'
        } catch (err) {
          errorMsg = String(err)
        } finally {
          busy = false
          if (!disposed) patchUI()
        }
      })()
    })

    container.querySelector('#playTuneGfxBtn')?.addEventListener('click', () => ctx.switchView('graphics'))
    container.querySelector('#playManageModsBtn')?.addEventListener('click', () => ctx.switchView('mods'))
    container.querySelector('#playSystemBtn')?.addEventListener('click', () => ctx.switchView('system'))
    container.querySelector('#playOpenSavesBtn')?.addEventListener('click', () => {
      void invoke('open_folder', { kind: 'saves' }).catch((err) => {
        errorMsg = String(err)
        patchUI()
      })
    })

    patchUI()
  }

  renderShell()
  const unsubProcess = ctx.onProcessChange((running) => {
    if (wasRunning && !running) {
      lastExitAt = performance.now()
    }
    wasRunning = running
    if (!running && pipelineState.phase !== 'idle' && pipelineState.phase !== 'error') {
      pipeline.notifyProcessExit()
    }
    if (!disposed) patchUI()
  })
  const onOpenWhatsNewEvent = () => {
    if (!disposed) openWhatsNew()
  }
  const onKeyDown = (ev: KeyboardEvent) => {
    if (ev.key === 'Escape' && whatsNewOpen && !disposed) {
      dismissWhatsNew()
    }
  }
  window.addEventListener('dukkan:open-whats-new', onOpenWhatsNewEvent)
  window.addEventListener('keydown', onKeyDown)

  void listen<ArabicProgress>('arabic-progress', (ev) => {
    if (disposed) return
    const p = ev.payload
    if (!p) return
    const pct = p.total && p.total > 0 ? ` (${Math.min(100, Math.round((p.bytes / p.total) * 100))}%)` : ''
    arabicProgressMsg = `${p.message}${pct}`
    patchUI()
  }).then((fn) => {
    if (disposed) {
      fn()
      return
    }
    arabicUnlisten = fn
  }).catch(() => undefined)

  void ctx.syncProcessState().catch(() => undefined)
  void loadLiveStatus()

  return () => {
    disposed = true
    window.removeEventListener('dukkan:open-whats-new', onOpenWhatsNewEvent)
    window.removeEventListener('keydown', onKeyDown)
    arabicUnlisten?.()
    arabicUnlisten = null
    unsubProcess()
    pipeline.dispose()
    if (cleanupMigration) {
      cleanupMigration()
      cleanupMigration = null
    }
  }
}
