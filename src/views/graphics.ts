import { invoke } from '@tauri-apps/api/core'
import { open, save } from '@tauri-apps/plugin-dialog'
import {
  allowedFrameGenChoices,
  allowedResolutions,
  clampFrameGen,
  clampResolution,
  effectiveFrameGenBackend,
  frameGenLabel,
  hardwareSummaryPill,
  monitorMaxLabel,
} from '../hardware-caps'
import { getLang, tText } from '../i18n/index'
import {
  computeTrimPlan,
  currentFit,
  dismissFitWarning,
  fetchLmbConfigFit,
  getLastFitTrim,
  renderCompactFitMeter,
  renderFitHint,
  setLastFitTrim,
} from '../vram-fit'
import type { ConfigFit } from '../budget'
import type {
  Config,
  Hardware,
  LmbChoiceDto,
  LmbFeatureTruthDto,
  LmbPresetDto,
  LmbRawKeyMetaDto,
  LmbSettingMetaDto,
  LmbStateDto,
  LmbValuePatch,
  ProfileApplyResult,
  ProfileListResult,
  ShellViewContext,
  UserProfile,
  Values,
} from '../types'

const PRESET_ORDER = [
  'ultra_low_6gb',
  'low_spec_8gb',
  'series_s',
  'series_x',
  'ps5_pro',
  'high_end_pc',
  'exp_crisp_rt',
  'exp_ray_recon',
] as const

const LTR_TIER_TOKEN_RE = /(RTX 8 GB\+|DLSS Preset K|Crisp RT|\+300–500 MiB VRAM|~2–5%|~10–18%|6 GB|8 GB|10 GB|16 GB|\bRTX\b)/g

const formatTierText = (raw: string): string =>
  raw
    .split(LTR_TIER_TOKEN_RE)
    .map((part, idx) => (idx % 2 === 1 ? bdi(part) : esc(part)))
    .join('')

const isRtxCapableHardware = (hw: Hardware | undefined): boolean => {
  if (!hw) return false
  const arch = (hw.arch ?? '').toLowerCase()
  const gpu = (hw.gpu ?? '').toLowerCase()
  if (gpu.includes('gtx')) return false
  return (
    gpu.includes('rtx') ||
    arch === 'ampere' ||
    arch === 'ada' ||
    arch === 'blackwell' ||
    (arch === 'turing' && !gpu.includes('gtx'))
  )
}

const ESSENTIAL_AND_HIDDEN_KEYS: Record<string, true> = {
  'display.resolution': true,
  'graphics.upscaler': true,
  'graphics.upscaler_mode': true,
  'graphics.dlss_mode': true,
  'graphics.ray_reconstruction': true,
  'graphics.fg_backend': true,
  'graphics.frame_generator': true,
  'graphics.frame_generation': true,
  'graphics.fg_multiplier': true,
  'display.window_mode': true,
  'graphics.frame_rate': true,
  'display.frame_rate': true,
  'meta.profile': true,
}

const FPS_SNAP_CHOICES = ['30', '60', '120', '144', '240', 'unlimited'] as const

const ADV_TABS = [
  { id: 'graphics', labelKey: 'ovh.advanced.sections.graphics', fallbackEn: 'Quality & Textures', fallbackAr: 'الجودة والقوام' },
  { id: 'displayHdr', labelKey: 'ovh.advanced.sections.displayHdr', fallbackEn: 'Display & HDR', fallbackAr: 'العرض و HDR' },
  { id: 'overlayHud', labelKey: 'ovh.advanced.sections.overlayHud', fallbackEn: 'Overlay & HUD', fallbackAr: 'المؤشرات وواجهة العرض' },
  { id: 'experimental', labelKey: 'ovh.advanced.sections.experimental', fallbackEn: 'Experimental', fallbackAr: 'تجريبي' },
  { id: 'preLaunch', labelKey: 'ovh.advanced.sections.preLaunch', fallbackEn: 'Startup & Memory', fallbackAr: 'التشغيل والذاكرة' },
  { id: 'raw', labelKey: 'ovh.advanced.sections.rawEngineTweaks', fallbackEn: 'Raw Engine Tweaks', fallbackAr: 'تعديلات المحرك المباشرة' },
] as const

type AdvTabId = (typeof ADV_TABS)[number]['id']

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const isTruthy = (v: string | undefined): boolean => {
  if (!v) return false
  const n = v.trim().toLowerCase()
  return n === 'on' || n === 'true' || n === '1' || n === 'yes' || n === 'enabled'
}

const fullKey = (section: string, key: string): string => `${section}.${key}`

function findSetting(settings: LmbSettingMetaDto[], candidates: string[]): LmbSettingMetaDto | undefined {
  for (const cand of candidates) {
    if (cand.includes('.')) {
      const hit = settings.find((s) => fullKey(s.section, s.key) === cand)
      if (hit) return hit
    } else {
      const hit = settings.find((s) => s.key === cand)
      if (hit) return hit
    }
  }
  return undefined
}

function adaptLmbValuesForVramFit(state: LmbStateDto, settings: LmbSettingMetaDto[]): Values {
  const out: Values = {}
  for (const [k, v] of Object.entries(state.values)) {
    const dot = k.indexOf('.')
    const bare = dot >= 0 ? k.slice(dot + 1) : k
    out[bare] = v
  }
  // Ensure common fit keys map cleanly
  const rrDef = findSetting(settings, ['graphics.ray_reconstruction', 'ray_reconstruction'])
  if (rrDef) {
    out.ray_reconstruction = state.values[fullKey(rrDef.section, rrDef.key)] ?? rrDef.defaultValue
  }
  const fgDef = findSetting(settings, ['graphics.frame_generation', 'graphics.fg_multiplier', 'frame_generation', 'fg_multiplier'])
  if (fgDef) {
    out.frame_generation = state.values[fullKey(fgDef.section, fgDef.key)] ?? fgDef.defaultValue
  }
  const fgBackendDef = findSetting(settings, ['graphics.fg_backend', 'graphics.frame_generator', 'fg_backend', 'frame_generator'])
  if (fgBackendDef) {
    const rawFg = state.values[fullKey(fgBackendDef.section, fgBackendDef.key)] ?? fgBackendDef.defaultValue
    out.frame_generator = narrowFrameGenerator(rawFg)
  }
  const upscalerDef = findSetting(settings, ['graphics.upscaler', 'upscaler'])
  if (upscalerDef) {
    out.upscaler = state.values[fullKey(upscalerDef.section, upscalerDef.key)] ?? upscalerDef.defaultValue
  }
  const modeDef = findSetting(settings, ['graphics.upscaler_mode', 'graphics.dlss_mode', 'upscaler_mode', 'dlss_mode'])
  if (modeDef) {
    out.upscaler_mode = state.values[fullKey(modeDef.section, modeDef.key)] ?? modeDef.defaultValue
  }
  return out
}

const FRAME_GENERATORS = ['auto', 'dlss', 'dlss_streamline', 'dlss_ngx', 'fsr', 'mvfg', 'ditto', 'xess', 'skodar', 'off'] as const

function narrowFrameGenerator(value: string | undefined): Config['launch']['frameGenerator'] {
  if (value === 'dlss_streamline' || value === 'dlss_ngx') return 'dlss'
  if (value === 'dlss' || value === 'fsr' || value === 'mvfg' || value === 'ditto' || value === 'xess' || value === 'skodar') {
    return value
  }
  return 'auto'
}

function adaptConfigForVramFit(base: Config, state: LmbStateDto, hw: Hardware | undefined): Config {
  const resVal = state.values['display.resolution']
  const consoleVal = state.effectiveConsole === 'series-s' ? 'series-s' : 'series-x'
  const rawRes = (resVal ?? '').trim()
  const resolvedRes =
    rawRes && rawRes.toLowerCase() !== 'match_monitor'
      ? rawRes
      : hw?.monitorMaxWidth && hw?.monitorMaxHeight
        ? `${hw.monitorMaxWidth}x${hw.monitorMaxHeight}`
        : base.launch.resolution
  const resolved = effectiveFrameGenBackend(hw, state.values['graphics.fg_backend'] || base.launch.frameGenerator, state.pipeline.fgBackend)
  const fgBackend = narrowFrameGenerator(resolved)
  return {
    ...base,
    launch: {
      ...base.launch,
      console: consoleVal,
      resolution: resolvedRes,
      frameGenerator: fgBackend,
    },
  }
}

function pillClass(status: string): string {
  if (status === 'active') return 'is-ok'
  if (status === 'adjusted' || status === 'blocked' || status === 'overridden') return 'is-warn'
  return 'is-muted'
}

function formatTruthPill(label: string, truth: LmbFeatureTruthDto): string {
  const eff = truth.effective || 'off'
  const showDetail = Boolean(truth.detail && !eff.toLowerCase().includes(truth.detail.toLowerCase()))
  const detail = showDetail ? ` — ${truth.detail}` : ''
  const cls = pillClass(truth.status)
  return `<span class="gfx-pipeline-pill ${cls}" title="${esc(detail || truth.status)}">${esc(label)}: ${bdi(eff)}${showDetail ? ` · ${bdi(truth.detail!)}` : ''}</span>`
}

function tierName(presetId: string, preset?: LmbPresetDto): string {
  const localized = tText(`ovh.tiers.${presetId}.name`)
  if (localized && !localized.startsWith('ovh.tiers.')) return localized
  if (presetId === 'ultra_low_6gb') {
    return getLang() === 'ar' ? 'منخفض جداً (6 جيجابايت)' : 'Ultra Low (6 GB)'
  }
  return preset?.label ?? presetId
}

function tierDesc(presetId: string, preset?: LmbPresetDto): string {
  const localized = tText(`ovh.tiers.${presetId}.desc`)
  if (localized && !localized.startsWith('ovh.tiers.')) return localized
  if (presetId === 'ultra_low_6gb') {
    return getLang() === 'ar'
      ? 'مُحسّن لبطاقات 6 GB VRAM'
      : 'Tuned for 6 GB VRAM GPUs'
  }
  return preset?.description ?? ''
}

function tabLabel(tabId: AdvTabId, isAr: boolean): string {
  const meta = ADV_TABS.find((x) => x.id === tabId)
  if (!meta) return tabId
  const localized = tText(meta.labelKey)
  if (localized && !localized.startsWith('ovh.')) return localized
  return isAr ? meta.fallbackAr : meta.fallbackEn
}

function settingSearchText(def: LmbSettingMetaDto): string {
  return `${def.label} ${def.section}.${def.key} ${def.section} ${def.key} ${def.tab}`.toLowerCase()
}

function rawSearchText(raw: LmbRawKeyMetaDto): string {
  return `${raw.label} raw_block.${raw.key} raw_block ${raw.key} raw engine tweaks`.toLowerCase()
}

export function mountGraphicsView(container: HTMLElement, ctx: ShellViewContext): () => void {
  let disposed = false
  let hw: Hardware | undefined
  let hwPending = true
  let lmbState: LmbStateDto | null = null
  let activeTab: AdvTabId = 'graphics'
  let searchQuery = ''
  let busy = false
  let toastText = ''
  let toastTone: 'ok' | 'warn' | 'danger' | '' = ''
  let toastTimer: number | undefined
  let advancedBuiltForKeyCount = -1
  let fitSeq = 0
  let latestFit: ConfigFit | null = null
  let profilesState: ProfileListResult = { profiles: [], activeProfile: null, hasUndoSnapshot: false }
  let selectedProfileId = ''
  let profileBusy = false
  let profileActionMode: 'none' | 'save' | 'rename' | 'delete' = 'none'
  let profileNameDraft = ''
  let profileIncludeKeybinds = true

  // Build skeleton ONCE on mount (zero full-container innerHTML rewrites on edits).
  container.innerHTML = `
    <div class="vc-stack gfx-root">
      <div class="vc-card">
        <div class="vc-card-head">
          <div>
            <h2 class="vc-card-title" data-el="page-title"></h2>
            <p class="vc-card-sub" data-el="hw-summary"></p>
          </div>
          <div class="vc-row">
            <span class="badge-custom" data-el="custom-badge" hidden></span>
            <button type="button" class="gfx-reset-btn" data-el="header-reset-btn"></button>
          </div>
        </div>
        <div data-el="lock-banner" class="vc-banner is-danger" hidden role="alert"></div>
        <div data-el="vram-meter"></div>
      </div>
      <div class="vc-toast-host" aria-live="polite"><div data-el="toast" class="vc-toast" hidden role="status"></div></div>

      <section class="vc-card" data-el="profiles-card">
        <div class="vc-card-head">
          <div>
            <h3 class="vc-card-title" data-el="profiles-title"></h3>
            <p class="vc-card-sub" data-el="profiles-sub"></p>
          </div>
          <span class="vc-badge vc-badge-accent" data-el="profiles-active-badge" hidden></span>
        </div>
        <div class="gfx-profiles-bar" data-el="profiles-bar">
          <select class="gfx-profile-select" data-el="profile-select"></select>
          <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" data-el="profile-apply-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-save-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-update-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-rename-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-delete-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-undo-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-export-btn"></button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-el="profile-import-btn"></button>
        </div>
        <div data-el="profile-inline-slot"></div>
      </section>

      <section class="vc-card">
        <div class="vc-card-head">
          <h3 class="vc-card-title" data-el="presets-title"></h3>
        </div>
        <div class="gfx-preset-grid" data-el="preset-grid"></div>
      </section>

      <section class="vc-card">
        <div class="vc-card-head">
          <h3 class="vc-card-title" data-el="essentials-title"></h3>
          <span class="vc-badge vc-badge-muted" data-el="monitor-cap-pill"></span>
        </div>
        <div class="gfx-essentials-strip" data-el="essentials-strip">
          <div class="gfx-field" data-ess="resolution"></div>
          <div class="gfx-field" data-ess="upscaler"></div>
          <div class="gfx-field" data-ess="upscaler_mode"></div>
          <div class="gfx-field" data-ess="ray_reconstruction"></div>
          <div class="gfx-field" data-ess="fg_backend"></div>
          <div class="gfx-field" data-ess="frame_generation"></div>
          <div class="gfx-field" data-ess="window_mode"></div>
          <div class="gfx-field" data-ess="frame_rate"></div>
          <div class="gfx-pipeline-pills" data-el="pipeline-pills"></div>
        </div>
      </section>

      <details class="gfx-advanced-panel" data-el="advanced-panel">
        <summary class="gfx-advanced-summary">
          <span class="gfx-acc-title" data-el="advanced-summary-title"></span>
          <span class="vc-badge vc-badge-muted" data-el="advanced-summary-count"></span>
        </summary>
        <div class="gfx-advanced-body">
          <div class="gfx-toolbar">
            <input type="search" class="gfx-search-input" data-el="search-input" autocomplete="off" spellcheck="false" />
            <button type="button" class="gfx-reset-btn" data-el="reset-preset-btn"></button>
          </div>
          <div class="gfx-tab-bar" role="tablist" data-el="tab-bar"></div>
          <div class="vc-banner is-warn" data-el="raw-warning" hidden></div>
          <div class="gfx-row-list" data-el="row-list"></div>
        </div>
      </details>
    </div>
  `

  const q = <T extends HTMLElement>(el: string): T => container.querySelector<T>(`[data-el="${el}"]`)!
  const els = {
    pageTitle: q<HTMLElement>('page-title'),
    hwSummary: q<HTMLElement>('hw-summary'),
    customBadge: q<HTMLElement>('custom-badge'),
    headerResetBtn: q<HTMLButtonElement>('header-reset-btn'),
    lockBanner: q<HTMLElement>('lock-banner'),
    vramMeter: q<HTMLElement>('vram-meter'),
    toast: q<HTMLElement>('toast'),
    presetsTitle: q<HTMLElement>('presets-title'),
    presetGrid: q<HTMLElement>('preset-grid'),
    essentialsTitle: q<HTMLElement>('essentials-title'),
    monitorCapPill: q<HTMLElement>('monitor-cap-pill'),
    essentialsStrip: q<HTMLElement>('essentials-strip'),
    pipelinePills: q<HTMLElement>('pipeline-pills'),
    advancedPanel: q<HTMLDetailsElement>('advanced-panel'),
    advancedSummaryTitle: q<HTMLElement>('advanced-summary-title'),
    advancedSummaryCount: q<HTMLElement>('advanced-summary-count'),
    searchInput: q<HTMLInputElement>('search-input'),
    resetPresetBtn: q<HTMLButtonElement>('reset-preset-btn'),
    tabBar: q<HTMLElement>('tab-bar'),
    rawWarning: q<HTMLElement>('raw-warning'),
    rowList: q<HTMLElement>('row-list'),
    profilesTitle: q<HTMLElement>('profiles-title'),
    profilesSub: q<HTMLElement>('profiles-sub'),
    profilesActiveBadge: q<HTMLElement>('profiles-active-badge'),
    profileSelect: q<HTMLSelectElement>('profile-select'),
    profileApplyBtn: q<HTMLButtonElement>('profile-apply-btn'),
    profileSaveBtn: q<HTMLButtonElement>('profile-save-btn'),
    profileUpdateBtn: q<HTMLButtonElement>('profile-update-btn'),
    profileRenameBtn: q<HTMLButtonElement>('profile-rename-btn'),
    profileDeleteBtn: q<HTMLButtonElement>('profile-delete-btn'),
    profileUndoBtn: q<HTMLButtonElement>('profile-undo-btn'),
    profileExportBtn: q<HTMLButtonElement>('profile-export-btn'),
    profileImportBtn: q<HTMLButtonElement>('profile-import-btn'),
    profileInlineSlot: q<HTMLElement>('profile-inline-slot'),
  }

  const essSlots = {
    resolution: container.querySelector<HTMLElement>('[data-ess="resolution"]')!,
    upscaler: container.querySelector<HTMLElement>('[data-ess="upscaler"]')!,
    upscaler_mode: container.querySelector<HTMLElement>('[data-ess="upscaler_mode"]')!,
    ray_reconstruction: container.querySelector<HTMLElement>('[data-ess="ray_reconstruction"]')!,
    fg_backend: container.querySelector<HTMLElement>('[data-ess="fg_backend"]')!,
    frame_generation: container.querySelector<HTMLElement>('[data-ess="frame_generation"]')!,
    window_mode: container.querySelector<HTMLElement>('[data-ess="window_mode"]')!,
    frame_rate: container.querySelector<HTMLElement>('[data-ess="frame_rate"]')!,
  }

  const showToast = (msg: string, tone: 'ok' | 'warn' | 'danger' = 'ok') => {
    toastText = msg
    toastTone = tone
    patchToast()
    if (toastTimer) window.clearTimeout(toastTimer)
    toastTimer = window.setTimeout(() => {
      if (disposed) return
      toastText = ''
      toastTone = ''
      patchToast()
    }, 3600)
  }

  const patchToast = () => {
    if (!toastText) {
      els.toast.hidden = true
      els.toast.textContent = ''
      els.toast.className = 'vc-toast'
      return
    }
    els.toast.hidden = false
    els.toast.textContent = toastText
    els.toast.className = `vc-toast${toastTone === 'ok' ? ' is-ok' : toastTone === 'warn' ? ' is-warn' : toastTone === 'danger' ? ' is-danger' : ''}`
  }

  const setBusy = (next: boolean) => {
    busy = next
    if (lmbState) {
      patchLockAndButtons(lmbState)
    }
  }

  const applyPatches = async (patches: LmbValuePatch[]) => {
    if (!lmbState || patches.length === 0) return
    setBusy(true)
    try {
      const updated = await invoke<LmbStateDto>('lmb_set_values', { patches })
      if (disposed) return
      lmbState = updated
      patchState(updated)
    } catch (err) {
      if (!disposed) {
        showToast(String(err), 'danger')
      }
    } finally {
      if (!disposed) setBusy(false)
    }
  }

  const applyPreset = async (presetId: string) => {
    if (!lmbState) return
    const isAr = getLang() === 'ar'
    setBusy(true)
    try {
      const updated = await invoke<LmbStateDto>('lmb_apply_preset', { presetId })
      if (disposed) return
      lmbState = updated
      patchState(updated)
      const label = tierName(presetId, updated.presets.find((p) => p.id === presetId))
      showToast(isAr ? `تم تطبيق الإعداد: ${label}` : `Applied preset: ${label}`, 'ok')
    } catch (err) {
      if (!disposed) showToast(String(err), 'danger')
    } finally {
      if (!disposed) setBusy(false)
    }
  }

  const resetToRecommendedOrPreset = async () => {
    if (!lmbState) return
    const isAr = getLang() === 'ar'
    setBusy(true)
    try {
      const updated =
        lmbState.activePreset.toLowerCase() === 'custom'
          ? await invoke<LmbStateDto>('lmb_reset_to_recommended')
          : await invoke<LmbStateDto>('lmb_apply_preset', { presetId: lmbState.activePreset })
      if (disposed) return
      lmbState = updated
      patchState(updated)
      showToast(isAr ? 'تمت إعادة ضبط الإعدادات بنجاح' : 'Settings reset to preset', 'ok')
    } catch (err) {
      if (!disposed) showToast(String(err), 'danger')
    } finally {
      if (!disposed) setBusy(false)
    }
  }

  // Build static preset cards once state arrives
  let presetCardsBuilt = false
  const ensurePresetCards = (state: LmbStateDto) => {
    if (presetCardsBuilt) return
    presetCardsBuilt = true
    const byId = new Map(state.presets.map((p) => [p.id, p]))
    const orderedIds = [
      ...PRESET_ORDER.filter((id) => byId.has(id)),
      ...state.presets.map((p) => p.id).filter((id) => !PRESET_ORDER.includes(id as (typeof PRESET_ORDER)[number])),
    ]
    els.presetGrid.innerHTML = orderedIds
      .map((id) => {
        const preset = byId.get(id)
        const isExp = Boolean(preset?.experimental)
        return `<button type="button" class="gfx-preset-card${isExp ? ' is-experimental' : ''}" data-preset-id="${esc(id)}">
          <div class="vc-row-between" style="width:100%;gap:6px">
            <strong data-preset-name="${esc(id)}"></strong>
            <span class="badge-experimental" data-preset-exp="${esc(id)}"${isExp ? '' : ' hidden'}></span>
            <span class="badge-recommended" data-preset-rec="${esc(id)}" hidden></span>
          </div>
          <span class="gfx-row-desc" data-preset-desc="${esc(id)}"></span>
          <span class="vc-badge vc-badge-muted" data-preset-console="${esc(id)}">${preset?.console ? bdi(preset.console.toLowerCase() === 'series-s' ? 'Xbox Series S' : preset.console.toLowerCase() === 'series-x' ? 'Xbox Series X' : preset.console) : ''}</span>
        </button>`
      })
      .join('')

    els.presetGrid.querySelectorAll<HTMLButtonElement>('[data-preset-id]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const id = btn.dataset.presetId
        if (!id || busy || lmbState?.lock.locked) return
        void applyPreset(id)
      })
    })
  }

  const buildTabsOnce = () => {
    if (els.tabBar.children.length > 0) return
    els.tabBar.innerHTML = ADV_TABS.map(
      (tab) => `<button type="button" role="tab" class="gfx-tab-btn" data-adv-tab="${tab.id}" aria-selected="false"></button>`,
    ).join('')
    els.tabBar.querySelectorAll<HTMLButtonElement>('[data-adv-tab]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const next = btn.dataset.advTab as AdvTabId | undefined
        if (!next || next === activeTab) return
        activeTab = next
        patchTabs()
        patchFilterAndTabVisibility()
      })
    })
  }

  const patchTabs = () => {
    const isAr = getLang() === 'ar'
    els.tabBar.querySelectorAll<HTMLButtonElement>('[data-adv-tab]').forEach((btn) => {
      const id = btn.dataset.advTab as AdvTabId
      const isAct = id === activeTab
      btn.classList.toggle('is-active', isAct)
      btn.setAttribute('aria-selected', String(isAct))
      btn.textContent = tabLabel(id, isAr)
    })
  }

  const renderControlInput = (
    section: string,
    key: string,
    kind: string,
    choices: LmbChoiceDto[],
    min: number | null,
    max: number | null,
    step: number | null,
    unit: string | null,
    floatValues: number[] | null,
    isRestartLocked: boolean,
  ): string => {
    const fk = fullKey(section, key)
    const disAttr = isRestartLocked ? ' disabled' : ''
    if (kind === 'bool') {
      return `<label class="vc-toggle">
        <input type="checkbox" data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="bool"${disAttr} />
        <span data-ctl-state="${esc(fk)}"></span>
      </label>`
    }
    if (kind === 'enum' || (choices && choices.length > 0)) {
      const opts = choices
        .map((c) => `<option value="${esc(c.value)}">${esc(c.label)}</option>`)
        .join('')
      return `<select data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="enum"${disAttr}>${opts}</select>`
    }
    if (kind === 'floatStep' && floatValues && floatValues.length > 0) {
      const opts = floatValues
        .map((n) => `<option value="${esc(String(n))}">${esc(String(n))}</option>`)
        .join('')
      return `<select data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="floatStep"${disAttr}>${opts}</select>`
    }
    if (kind === 'intRange') {
      const minA = min !== null ? ` min="${min}"` : ''
      const maxA = max !== null ? ` max="${max}"` : ''
      const stepA = step !== null ? ` step="${step}"` : ''
      const unitHtml = unit ? `<span class="gfx-row-desc">${bdi(unit)}</span>` : ''
      return `<div class="vc-row" style="flex-wrap:nowrap">
        <input type="range" data-ctl-range="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}"${minA}${maxA}${stepA}${disAttr} />
        <input type="number" data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="intRange"${minA}${maxA}${stepA}${disAttr} style="width:76px" />
        ${unitHtml}
      </div>`
    }
    if (kind === 'u32' || kind === 'i32' || kind === 'f32') {
      const stepA = kind === 'f32' ? ' step="0.01"' : ' step="1"'
      return `<input type="number" data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="${esc(kind)}"${stepA}${disAttr} />`
    }
    if (kind === 'resolution') {
      const resChoices = allowedResolutions(hw, 'advanced')
      const opts = resChoices
        .map((r) => `<option value="${esc(r)}">${esc(r)}</option>`)
        .join('')
      return `<select data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="resolution"${disAttr}>${opts}</select>`
    }
    return `<input type="text" data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(section)}" data-ctl-name="${esc(key)}" data-ctl-kind="text"${disAttr} />`
  }

  const bindRowControlListeners = (root: HTMLElement) => {
    root.querySelectorAll<HTMLInputElement | HTMLSelectElement>('[data-ctl-key]').forEach((input) => {
      const sec = input.dataset.ctlSec ?? ''
      const name = input.dataset.ctlName ?? ''
      const kind = input.dataset.ctlKind ?? 'text'
      if (kind === 'bool' && input instanceof HTMLInputElement) {
        input.addEventListener('change', () => {
          void applyPatches([{ section: sec, key: name, value: input.checked ? 'on' : 'off' }])
        })
      } else {
        input.addEventListener('change', () => {
          const val = input.value.trim()
          void applyPatches([{ section: sec, key: name, value: val === '' ? null : val }])
        })
      }
    })
    root.querySelectorAll<HTMLInputElement>('[data-ctl-range]').forEach((range) => {
      const fk = range.dataset.ctlRange ?? ''
      const sec = range.dataset.ctlSec ?? ''
      const name = range.dataset.ctlName ?? ''
      const num = root.querySelector<HTMLInputElement>(`input[data-ctl-key="${CSS.escape(fk)}"]`)
      range.addEventListener('input', () => {
        if (num) num.value = range.value
      })
      range.addEventListener('change', () => {
        void applyPatches([{ section: sec, key: name, value: range.value }])
      })
    })
    root.querySelectorAll<HTMLButtonElement>('[data-row-reset]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const sec = btn.dataset.resetSec ?? ''
        const name = btn.dataset.resetName ?? ''
        void applyPatches([{ section: sec, key: name, value: null }])
      })
    })
  }

  const buildAdvancedRowsOnce = (state: LmbStateDto) => {
    const countKey = state.settings.length * 1000 + state.rawKeys.length
    if (advancedBuiltForKeyCount === countKey) return
    advancedBuiltForKeyCount = countKey

    const isAr = getLang() === 'ar'
    const resetTitle = isAr ? 'إعادة ضبط' : 'Reset'
    const settingRows = state.settings
      .filter((def) => {
        const fk = fullKey(def.section, def.key)
        if (def.section === 'controls') return false
        if (fk === 'graphics.rr_rt_blend' && def.choices.length <= 1) return false
        return true
      })
      .map((def) => {
        const fk = fullKey(def.section, def.key)
        const isShownAbove = fk in ESSENTIAL_AND_HIDDEN_KEYS
        const whenBadge = def.when === 'restart'
          ? `<span class="vc-badge vc-badge-warn" style="font-size:10px;padding:1px 6px;">${esc(isAr ? 'يتطلب إعادة تشغيل' : 'Restart needed')}</span>`
          : `<span class="vc-badge vc-badge-muted" style="font-size:10px;padding:1px 6px;">${esc(isAr ? 'فوري' : 'Instant')}</span>`
        const rowTip = [
          fk,
          isShownAbove ? (isAr ? 'ظاهر بالأعلى أيضاً' : 'Also shown in Essentials above') : '',
        ].filter(Boolean).join(' · ')
        const choices = fk === 'ui.perf_overlay'
          ? [
              { value: 'off', label: isAr ? 'إيقاف' : 'Off' },
              { value: 'mini', label: isAr ? 'مصغّر' : 'Mini' },
              { value: 'medium', label: isAr ? 'كامل' : 'Full' },
            ]
          : def.choices
        const effectiveTab = fk === 'display.gamma'
          ? 'displayHdr'
          : (def.key === 'vram_limit' || def.key === 'card_budget' || def.key === 'stream_budget')
            ? 'graphics'
            : def.tab
        const ctl = renderControlInput(
          def.section,
          def.key,
          def.kind,
          choices,
          def.min,
          def.max,
          def.step,
          def.unit,
          def.floatValues,
          false,
        )
        return `<div class="gfx-row" data-row-key="${esc(fk)}" data-row-tab="${esc(effectiveTab)}" data-row-hidden-default="${isShownAbove ? '1' : '0'}" data-row-when="${esc(def.when)}" data-row-default="${esc(def.defaultValue)}" data-search="${esc(settingSearchText(def))}" title="${esc(rowTip)}">
          <div class="gfx-row-meta">
            <span class="gfx-row-label">${esc(def.label)}</span>
            <span class="gfx-row-desc">${whenBadge}</span>
          </div>
          <div>${ctl}</div>
          <button type="button" class="gfx-reset-btn" data-row-reset="1" data-reset-sec="${esc(def.section)}" data-reset-name="${esc(def.key)}" title="${esc(resetTitle)}">↺</button>
        </div>`
      })

    const rawRows = state.rawKeys.map((raw) => {
      const fk = fullKey('raw_block', raw.key)
      const whenBadge = raw.when === 'restart'
        ? `<span class="vc-badge vc-badge-warn" style="font-size:10px;padding:1px 6px;">${esc(isAr ? 'يتطلب إعادة تشغيل' : 'Restart needed')}</span>`
        : `<span class="vc-badge vc-badge-muted" style="font-size:10px;padding:1px 6px;">${esc(isAr ? 'فوري' : 'Instant')}</span>`
      const rawTip = `+${raw.offset} · ${raw.key}`
      const ctl = renderControlInput(
        'raw_block',
        raw.key,
        raw.kind,
        raw.choices,
        null,
        null,
        null,
        null,
        null,
        false,
      )
      return `<div class="gfx-row" data-row-key="${esc(fk)}" data-row-tab="raw" data-row-when="${esc(raw.when)}" data-row-default="" data-search="${esc(rawSearchText(raw))}" title="${esc(rawTip)}">
        <div class="gfx-row-meta">
          <span class="gfx-row-label">${esc(raw.label)}</span>
          <span class="gfx-row-desc">${whenBadge}</span>
        </div>
        <div>${ctl}</div>
        <button type="button" class="gfx-reset-btn" data-row-reset="1" data-reset-sec="raw_block" data-reset-name="${esc(raw.key)}" title="${esc(resetTitle)}">↺</button>
      </div>`
    })

    els.rowList.innerHTML = [...settingRows, ...rawRows].join('')
    bindRowControlListeners(els.rowList)
    els.advancedSummaryCount.textContent = `${state.settings.length + state.rawKeys.length}`
  }

  let essentialsBuilt = false
  const buildEssentialsOnce = (state: LmbStateDto) => {
    if (essentialsBuilt) return
    essentialsBuilt = true
    const isAr = getLang() === 'ar'
    const settings = state.settings

    const resDef = findSetting(settings, ['display.resolution', 'resolution'])
    const upDef = findSetting(settings, ['graphics.upscaler', 'upscaler'])
    const upModeDef = findSetting(settings, ['graphics.upscaler_mode', 'graphics.dlss_mode', 'upscaler_mode', 'dlss_mode'])
    const rrDef = findSetting(settings, ['graphics.ray_reconstruction', 'ray_reconstruction'])
    const fgBackDef = findSetting(settings, ['graphics.fg_backend', 'graphics.frame_generator', 'fg_backend', 'frame_generator'])
    const fgMultDef = findSetting(settings, ['graphics.frame_generation', 'graphics.fg_multiplier', 'frame_generation', 'fg_multiplier'])
    const winDef = findSetting(settings, ['display.window_mode', 'window_mode'])
    const fpsDef = findSetting(settings, ['graphics.frame_rate', 'display.frame_rate', 'frame_rate'])

    const mountEssSlot = (
      slot: HTMLElement,
      label: string,
      def: LmbSettingMetaDto | undefined,
      overrideHtml?: string,
    ) => {
      if (!def) {
        slot.hidden = true
        return
      }
      slot.hidden = false
      slot.dataset.essKey = fullKey(def.section, def.key)
      slot.dataset.essWhen = def.when
      slot.innerHTML = `<label class="gfx-field-label">${esc(label)}</label>${
        overrideHtml ??
        renderControlInput(
          def.section,
          def.key,
          def.kind,
          def.choices,
          def.min,
          def.max,
          def.step,
          def.unit,
          def.floatValues,
          false,
        )
      }`
    }

    if (resDef) {
      const allowedRes = allowedResolutions(hw, 'advanced')
      const resOpts = allowedRes.map((r) => `<option value="${esc(r)}">${esc(r)}</option>`).join('')
      const fk = fullKey(resDef.section, resDef.key)
      mountEssSlot(
        essSlots.resolution,
        tText('ovh.essentials.resolution'),
        resDef,
        `<select data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(resDef.section)}" data-ctl-name="${esc(resDef.key)}" data-ctl-kind="resolution">${resOpts}</select>`,
      )
    } else {
      essSlots.resolution.hidden = true
    }

    mountEssSlot(essSlots.upscaler, tText('ovh.essentials.upscalerAndMode'), upDef)
    mountEssSlot(essSlots.upscaler_mode, isAr ? 'وضع مُحسّن الدقة' : 'Upscaler Mode', upModeDef)
    mountEssSlot(essSlots.ray_reconstruction, tText('ovh.essentials.rayReconstruction'), rrDef)
    mountEssSlot(essSlots.fg_backend, isAr ? 'محرك توليد الإطارات' : 'FG Backend', fgBackDef)

    if (fgMultDef) {
      const fgBackVal = fgBackDef ? state.values[fullKey(fgBackDef.section, fgBackDef.key)] : undefined
      const useMfg = state.values['graphics.mfg_unlocker'] === 'auto'
      const allowedFg = allowedFrameGenChoices(hw, fgBackVal, useMfg, state.pipeline.fgBackend)
      const opts = allowedFg
        .map((val) => `<option value="${esc(val)}">${esc(frameGenLabel(val, hw, fgBackVal, isAr, state.pipeline.fgBackend))}</option>`)
        .join('')
      const fk = fullKey(fgMultDef.section, fgMultDef.key)
      mountEssSlot(
        essSlots.frame_generation,
        tText('ovh.essentials.frameGeneration'),
        fgMultDef,
        `<select data-ctl-key="${esc(fk)}" data-ctl-sec="${esc(fgMultDef.section)}" data-ctl-name="${esc(fgMultDef.key)}" data-ctl-kind="enum">${opts}</select>`,
      )
    } else {
      essSlots.frame_generation.hidden = true
    }

    mountEssSlot(essSlots.window_mode, tText('ovh.essentials.windowMode'), winDef)
    if (fpsDef) {
      essSlots.frame_rate.style.gridColumn = 'span 2'
      const fpsChipsHtml = `<div class="vc-row" style="gap:4px;margin-top:4px;flex-wrap:wrap" data-fps-chips="1">${FPS_SNAP_CHOICES.map((c) => `<button type="button" class="gfx-reset-btn" data-fps-chip="${esc(c)}" data-fps-sec="${esc(fpsDef.section)}" data-fps-name="${esc(fpsDef.key)}">${esc(c === 'unlimited' ? (isAr ? 'بلا حد' : 'Unlimited') : c)}</button>`).join('')}</div>`
      mountEssSlot(
        essSlots.frame_rate,
        tText('ovh.essentials.fpsCap'),
        fpsDef,
        renderControlInput(
          fpsDef.section,
          fpsDef.key,
          fpsDef.kind,
          fpsDef.choices,
          fpsDef.min,
          fpsDef.max,
          fpsDef.step,
          fpsDef.unit,
          fpsDef.floatValues,
          false,
        ) + fpsChipsHtml,
      )
      essSlots.frame_rate.querySelectorAll<HTMLButtonElement>('[data-fps-chip]').forEach((btn) => {
        btn.addEventListener('click', () => {
          const val = btn.dataset.fpsChip ?? ''
          const sec = btn.dataset.fpsSec ?? ''
          const name = btn.dataset.fpsName ?? ''
          void applyPatches([{ section: sec, key: name, value: val === 'unlimited' ? '0' : val }])
        })
      })
    } else {
      essSlots.frame_rate.hidden = true
    }

    bindRowControlListeners(els.essentialsStrip)
  }

  const patchFilterAndTabVisibility = () => {
    const isAr = getLang() === 'ar'
    const query = searchQuery.trim().toLowerCase()
    els.rawWarning.hidden = query.length > 0 || activeTab !== 'raw'
    if (!els.rawWarning.hidden) {
      els.rawWarning.textContent = isAr
        ? 'تحذير: تعديلات المحرك المباشرة متقدمة وقد تسبب عدم استقرار أو أخطاء بصرية.'
        : 'Warning: Raw engine tweaks are advanced and may cause instability or visual artifacts.'
    }
    let visibleCount = 0
    els.rowList.querySelectorAll<HTMLElement>('.gfx-row').forEach((row) => {
      const tab = row.dataset.rowTab ?? ''
      const hay = row.dataset.search ?? ''
      const hiddenDefault = row.dataset.rowHiddenDefault === '1'
      const matchesTab = query.length > 0 || (tab === activeTab && !hiddenDefault)
      const matchesSearch = query.length === 0 || hay.includes(query)
      const show = matchesTab && matchesSearch
      row.hidden = !show
      if (show) visibleCount += 1
    })
    els.advancedSummaryCount.textContent = `${visibleCount}`
  }

  const patchLockAndButtons = (state: LmbStateDto) => {
    const locked = state.lock.locked
    if (locked) {
      const hint = state.lock.reason || (state.lock.pid ? `PID ${state.lock.pid}` : '')
      els.lockBanner.hidden = false
      els.lockBanner.innerHTML = `${esc(tText('ovh.advanced.lockWarning'))}${hint ? ` · ${bdi(hint)}` : ''}`
    } else {
      els.lockBanner.hidden = true
      els.lockBanner.textContent = ''
    }

    els.presetGrid.querySelectorAll<HTMLButtonElement>('[data-preset-id]').forEach((btn) => {
      btn.disabled = busy || locked
    })
    els.headerResetBtn.disabled = busy || locked
    els.resetPresetBtn.disabled = busy || locked

    container.querySelectorAll<HTMLElement>('.gfx-row, [data-ess]').forEach((row) => {
      const disableRow = busy || locked
      row.querySelectorAll<HTMLInputElement | HTMLSelectElement | HTMLButtonElement>('input, select, button').forEach((el) => {
        el.disabled = disableRow
      })
    })
  }

  const patchStaticLabels = () => {
    const isAr = getLang() === 'ar'
    els.pageTitle.textContent = tText('ovh.nav.graphics')
    els.presetsTitle.textContent = isAr ? 'الإعدادات المسبقة' : 'Presets'
    els.essentialsTitle.textContent = tText('ovh.essentials.title')
    els.advancedSummaryTitle.textContent = isAr ? 'الإعدادات المتقدمة' : 'Advanced Settings'
    els.searchInput.placeholder = tText('ovh.advanced.searchPlaceholder')
    els.headerResetBtn.textContent = isAr ? 'إعادة ضبط الإعدادات الموصى بها' : 'Reset to Recommended'
    els.resetPresetBtn.textContent = isAr ? 'إعادة ضبط القسم' : 'Reset Active Preset'
    els.customBadge.textContent = tText('ovh.badges.custom')
    els.monitorCapPill.innerHTML = `${esc(tText('ovh.essentials.resolutionCapped'))}: ${bdi(monitorMaxLabel(hw))}`
    patchTabs()
  }

  const patchState = (state: LmbStateDto) => {
    const isAr = getLang() === 'ar'
    ensurePresetCards(state)
    buildTabsOnce()
    buildEssentialsOnce(state)
    buildAdvancedRowsOnce(state)
    patchStaticLabels()

    // Hardware summary pill
    const fgBack = state.values['graphics.fg_backend'] ?? state.pipeline.fgBackend
    const useMfg = state.values['graphics.mfg_unlocker'] === 'auto'
    els.hwSummary.textContent = hardwareSummaryPill(hw, fgBack, useMfg, state.pipeline.fgBackend)

    // Custom badge
    const activePresetNorm = (state.activePreset ?? '').toLowerCase()
    els.customBadge.hidden = activePresetNorm !== 'custom'

    const lowVramForHighEnd =
      activePresetNorm === 'high_end_pc' && Boolean(hw?.vramBytes && hw.vramBytes < 15.5 * 1024 ** 3)
    const highEndWarnHtml = lowVramForHighEnd
      ? `<div class="vc-banner is-warn" role="alert" style="margin-top:6px">${isAr ? `تحذير: وضع ${bdi('High-End PC')} يتطلب ${bdi('>= 16 GB VRAM')} وقد يسبب تقطيعاً شديداً على بطاقتك الحالية. اختر ${bdi('Series S')} أو ${bdi('Low-Spec')} لأداء مستقر.` : `Warning: High-End PC requires ${bdi('>= 16 GB VRAM')} and may severely stutter on your current GPU. Pick Series S or Low-Spec for smooth gameplay.`}</div>`
      : ''
    const hasGpuIdentity = Boolean(hw && (hw.vendorId || hw.gpu || hw.arch))
    const nonNvidiaForRayRecon =
      activePresetNorm === 'exp_ray_recon' && hasGpuIdentity && !isRtxCapableHardware(hw)
    const lowVramForRayRecon =
      activePresetNorm === 'exp_ray_recon' && Boolean(hw?.vramBytes && hw.vramBytes < 7.5 * 1024 ** 3)
    const vramGbText = hw?.vramBytes ? `${(hw.vramBytes / 1024 ** 3).toFixed(1)} GB` : ''
    const rayReconWarnHtml =
      nonNvidiaForRayRecon || lowVramForRayRecon
        ? `<div class="vc-banner is-warn" role="alert" data-warn="exp-ray-recon" style="margin-top:6px">${
            nonNvidiaForRayRecon && lowVramForRayRecon
              ? isAr
                ? `تحذير: وضع إعادة بناء الأشعة · ${bdi('RTX')} تجريبي ويتطلب كرت ${bdi('NVIDIA RTX')} بذاكرة ${bdi('>= 8 GB VRAM')} مع ${bdi('DLSS')} (بطاقتك الحالية: ${bdi(vramGbText)}). اختر إضاءة أوضح · ${bdi('8 GB')} أو الإعداد الموصى به.`
                : `Warning: ${bdi('Ray Reconstruction · RTX')} is experimental and requires an ${bdi('NVIDIA RTX')} GPU with ${bdi('>= 8 GB VRAM')} and ${bdi('DLSS')} (current: ${bdi(vramGbText)}). Pick ${bdi('Crisp RT · 8 GB')} or the Recommended preset.`
              : nonNvidiaForRayRecon
                ? isAr
                  ? `تحذير: وضع إعادة بناء الأشعة · ${bdi('RTX')} تجريبي ويتطلب كرت ${bdi('NVIDIA RTX')} ومُحسّن ${bdi('DLSS')}. قد لا يعمل على بطاقتك الحالية — اختر إضاءة أوضح · ${bdi('8 GB')} أو الإعداد الموصى به.`
                  : `Warning: ${bdi('Ray Reconstruction · RTX')} is experimental and requires an ${bdi('NVIDIA RTX')} GPU with ${bdi('DLSS')}. It may not work on your current GPU — pick ${bdi('Crisp RT · 8 GB')} or the Recommended preset.`
                : isAr
                  ? `تحذير: وضع إعادة بناء الأشعة · ${bdi('RTX')} تجريبي ويستهدف ${bdi('>= 8 GB VRAM')} وقد يسبب تقطيعاً أو ضغطاً على الذاكرة على بطاقتك (${bdi(vramGbText)}). اختر إضاءة أوضح · ${bdi('8 GB')} أو الإعداد الموصى به.`
                  : `Warning: ${bdi('Ray Reconstruction · RTX')} is experimental and targets ${bdi('>= 8 GB VRAM')} and may stutter or hit VRAM limits on your GPU (${bdi(vramGbText)}). Pick ${bdi('Crisp RT · 8 GB')} or the Recommended preset.`
          }</div>`
        : ''
    // Preset cards
    els.presetGrid.querySelectorAll<HTMLButtonElement>('[data-preset-id]').forEach((btn) => {
      const id = btn.dataset.presetId ?? ''
      const preset = state.presets.find((p) => p.id === id)
      const isExp = Boolean(preset?.experimental)
      btn.classList.toggle('is-active', activePresetNorm === id.toLowerCase())
      btn.classList.toggle('is-experimental', isExp)
      const nameEl = btn.querySelector<HTMLElement>(`[data-preset-name="${CSS.escape(id)}"]`)
      const descEl = btn.querySelector<HTMLElement>(`[data-preset-desc="${CSS.escape(id)}"]`)
      const recEl = btn.querySelector<HTMLElement>(`[data-preset-rec="${CSS.escape(id)}"]`)
      const expEl = btn.querySelector<HTMLElement>(`[data-preset-exp="${CSS.escape(id)}"]`)
      if (nameEl) nameEl.innerHTML = formatTierText(tierName(id, preset))
      if (descEl) descEl.innerHTML = formatTierText(tierDesc(id, preset))
      if (expEl) {
        expEl.hidden = !isExp
        if (isExp) expEl.textContent = tText('ovh.badges.experimental')
      }
      if (recEl) {
        const isRec = id === state.recommendedPreset
        recEl.hidden = !isRec
        if (isRec) recEl.textContent = `★ ${tText('ovh.badges.recommended')}`
      }
    })

    // VRAM Fit Meter (immediate local estimate + authoritative lmb_config_fit sync)
    const fitConfig = adaptConfigForVramFit(ctx.config, state, hw)
    const fitValues = adaptLmbValuesForVramFit(state, state.settings)
    const localFit = currentFit(hw, hwPending, true, fitConfig, fitValues)
    latestFit = localFit
    const renderVramFit = (fit: ConfigFit) => {
      const budgetLabel = isAr ? 'الميزانية المتاحة المقاسة (DXGI)' : 'Measured DXGI Available Budget'
      const estLabel = isAr ? 'تقدير استهلاك اللعبة (تقديري)' : 'Estimated Game Footprint (Estimate)'
      els.vramMeter.innerHTML = highEndWarnHtml + rayReconWarnHtml + (fit.budget_gb > 0
        ? `<div class="vc-row-between" style="font-size:12px;opacity:0.85;margin-bottom:4px"><span>${esc(estLabel)}: ${bdi(`${fit.estimated_gb.toFixed(2)} GB`)}</span><span>${esc(budgetLabel)}: ${bdi(`${fit.budget_gb.toFixed(2)} GB`)}</span></div>${renderCompactFitMeter(fit)}${renderFitHint(fit)}`
        : '')
      els.vramMeter.querySelector<HTMLButtonElement>('[data-action="trim-fit"]')?.addEventListener('click', () => {
        if (!lmbState || busy) return
        const plan = computeTrimPlan(hw, fitConfig, fitValues)
        if (!plan) return
        const patches = trimMapToLmbPatches(plan.applyLaunch, plan.applySettings)
        if (patches.length === 0) return
        setLastFitTrim(plan.undo)
        void applyPatches(patches)
      })
      els.vramMeter.querySelector<HTMLButtonElement>('[data-action="undo-fit"]')?.addEventListener('click', () => {
        if (!lmbState || busy) return
        const undo = getLastFitTrim()
        if (!undo) return
        const patches = trimMapToLmbPatches(undo.undoLaunch, undo.undoSettings)
        setLastFitTrim(undefined)
        if (patches.length > 0) void applyPatches(patches)
      })
      els.vramMeter.querySelector<HTMLButtonElement>('[data-action="dismiss-fit"]')?.addEventListener('click', () => {
        dismissFitWarning(hw, fitConfig, fitValues)
        renderVramFit(latestFit ?? localFit)
      })
    }
    renderVramFit(localFit)
    const seq = ++fitSeq
    void fetchLmbConfigFit(hw, hwPending, true, fitConfig, fitValues).then((remoteFit) => {
      if (disposed || seq !== fitSeq) return
      latestFit = remoteFit
      renderVramFit(remoteFit)
    })

    // Pipeline effective pills
    const p = state.pipeline
    const pillsHtml = [
      formatTruthPill(isAr ? 'مُحسّن الدقة' : 'Upscaler', p.upscaler),
      formatTruthPill(isAr ? 'توليد الإطارات' : 'Frame Gen', p.frameGen),
      formatTruthPill(isAr ? 'إعادة بناء الأشعة' : 'Ray Recon', p.rayReconstruction),
      p.latency.status !== 'off' ? formatTruthPill(isAr ? 'التأخير' : 'Latency', p.latency) : '',
      p.hdr.status !== 'off' ? formatTruthPill('HDR', p.hdr) : '',
    ].filter(Boolean).join('')
    els.pipelinePills.innerHTML = pillsHtml

    // Patch Essentials + Advanced hardware-clamped options if needed
    const resDef = findSetting(state.settings, ['display.resolution', 'resolution'])
    if (resDef) {
      const fk = fullKey(resDef.section, resDef.key)
      const allowedRes = allowedResolutions(hw, 'advanced')
      const clampedRes = clampResolution(state.values[fk], allowedRes)
      container.querySelectorAll<HTMLSelectElement>(`select[data-ctl-key="${CSS.escape(fk)}"]`).forEach((sel) => {
        if (sel.options.length !== allowedRes.length) {
          sel.innerHTML = allowedRes.map((r) => `<option value="${esc(r)}">${esc(r)}</option>`).join('')
        }
        sel.value = allowedRes.includes(state.values[fk] ?? '') ? state.values[fk] : clampedRes
      })
    }

    const fgMultDef = findSetting(state.settings, ['graphics.frame_generation', 'graphics.fg_multiplier', 'frame_generation', 'fg_multiplier'])
    if (fgMultDef) {
      const fk = fullKey(fgMultDef.section, fgMultDef.key)
      const useMfg = state.values['graphics.mfg_unlocker'] === 'auto'
      const allowedFg = allowedFrameGenChoices(hw, fgBack, useMfg, state.pipeline.fgBackend)
      const clampedFg = clampFrameGen(state.values[fk], allowedFg)
      container.querySelectorAll<HTMLSelectElement>(`select[data-ctl-key="${CSS.escape(fk)}"]`).forEach((sel) => {
        sel.innerHTML = allowedFg
          .map((val) => `<option value="${esc(val)}">${esc(frameGenLabel(val, hw, fgBack, isAr, state.pipeline.fgBackend))}</option>`)
          .join('')
        sel.value = allowedFg.includes((state.values[fk] ?? '').toLowerCase())
          ? (state.values[fk] ?? '').toLowerCase()
          : clampedFg
      })
    }

    // Patch active FPS snap chip highlight
    const fpsCur = (state.values['display.frame_rate'] ?? '').trim()
    essSlots.frame_rate.querySelectorAll<HTMLButtonElement>('[data-fps-chip]').forEach((chip) => {
      const cv = chip.dataset.fpsChip ?? ''
      const isAct = (cv === 'unlimited' && (fpsCur === '0' || fpsCur === 'unlimited')) || cv === fpsCur
      chip.classList.toggle('is-active', isAct)
    })

    // Patch all control values & modified classes across Essentials + Advanced
    container.querySelectorAll<HTMLInputElement | HTMLSelectElement>('[data-ctl-key]').forEach((input) => {
      const fk = input.dataset.ctlKey ?? ''
      const kind = input.dataset.ctlKind ?? 'text'
      if (fk === 'display.resolution' || fk === 'graphics.fg_multiplier') return
      const val = state.values[fk] ?? ''
      if (kind === 'bool' && input instanceof HTMLInputElement) {
        const checked = isTruthy(val)
        input.checked = checked
        const lbl = input.parentElement?.querySelector<HTMLElement>(`[data-ctl-state="${CSS.escape(fk)}"]`)
        if (lbl) lbl.textContent = checked ? (isAr ? 'مفعّل' : 'On') : (isAr ? 'إيقاف' : 'Off')
      } else if (kind === 'resolution' && input instanceof HTMLSelectElement) {
        const hasOpt = Array.from(input.options).some((o) => o.value === val)
        if (hasOpt) input.value = val
      } else {
        input.value = val
      }
    })

    container.querySelectorAll<HTMLInputElement>('[data-ctl-range]').forEach((range) => {
      const fk = range.dataset.ctlRange ?? ''
      if (fk in state.values) range.value = state.values[fk]
    })

    els.rowList.querySelectorAll<HTMLElement>('.gfx-row').forEach((row) => {
      const fk = row.dataset.rowKey ?? ''
      const defVal = row.dataset.rowDefault ?? ''
      const curVal = state.values[fk]
      const isModified = fk.startsWith('raw_block.')
        ? curVal !== undefined && curVal !== ''
        : curVal !== undefined && curVal !== defVal
      row.classList.toggle('gfx-row-modified', isModified)
    })

    patchLockAndButtons(state)

    // Inline Ray Reconstruction guard when upscaler !== DLSS (applied after lock pass so it persists)
    const upscalerVal = (state.values['graphics.upscaler'] ?? '').toLowerCase()
    const rrGuardOk = upscalerVal.includes('dlss') || upscalerVal === '' || upscalerVal === 'default'
    if (!rrGuardOk) {
      essSlots.ray_reconstruction.querySelectorAll<HTMLInputElement | HTMLSelectElement>('input, select').forEach((el) => {
        el.disabled = true
      })
    }
    essSlots.ray_reconstruction.title = rrGuardOk
      ? ''
      : (isAr ? 'يتطلب إعادة بناء الأشعة استخدام DLSS' : 'Ray Reconstruction requires DLSS upscaler')

    patchFilterAndTabVisibility()
  }

  // Event listeners for toolbar
  const trimMapToLmbPatches = (launchPatch: Partial<Config['launch']>, settingsPatch: Values): LmbValuePatch[] => {
    const patches: LmbValuePatch[] = []
    if (launchPatch.console !== undefined) patches.push({ section: 'meta', key: 'console', value: launchPatch.console })
    if (launchPatch.dlssPreset !== undefined) patches.push({ section: 'graphics', key: 'dlss_preset', value: launchPatch.dlssPreset })
    if (launchPatch.dlssInt8 !== undefined) patches.push({ section: 'graphics', key: 'dlss_int8', value: launchPatch.dlssInt8 })
    if (settingsPatch.upscaler !== undefined) patches.push({ section: 'graphics', key: 'upscaler', value: settingsPatch.upscaler })
    if (settingsPatch.upscaler_mode !== undefined) patches.push({ section: 'graphics', key: 'upscaler_mode', value: settingsPatch.upscaler_mode })
    if (settingsPatch.ray_reconstruction !== undefined) patches.push({ section: 'graphics', key: 'ray_reconstruction', value: settingsPatch.ray_reconstruction })
    if (settingsPatch.frame_warp !== undefined) patches.push({ section: 'graphics', key: 'frame_warp', value: settingsPatch.frame_warp })
    if (settingsPatch.frame_generation !== undefined) patches.push({ section: 'graphics', key: 'fg_multiplier', value: settingsPatch.frame_generation })
    return patches
  }

  const isBuiltInProfile = (p: UserProfile | undefined): boolean => Boolean(p?.isBuiltIn || p?.readOnly)

  const renderProfilesSection = () => {
    const isAr = getLang() === 'ar'
    const list = profilesState.profiles
    const activeId = profilesState.activeProfile ?? ''
    const currentId =
      selectedProfileId && list.some((p) => p.id === selectedProfileId)
        ? selectedProfileId
        : activeId && list.some((p) => p.id === activeId)
          ? activeId
          : (list[0]?.id ?? '')
    selectedProfileId = currentId
    const selected = list.find((p) => p.id === currentId)
    const activeProf = list.find((p) => p.id === activeId)
    const locked = isBuiltInProfile(selected)
    const activeLocked = isBuiltInProfile(activeProf)

    els.profilesTitle.textContent = isAr ? 'الملفات المحفوظة' : 'Saved Profiles'
    els.profilesSub.textContent = isAr
      ? 'احفظ أو بدّل أو صدّر توليفة إعداداتك الكاملة (lmb.toml والأزرار) في أي وقت.'
      : 'Save, apply, undo, or export/import full graphics profiles (.json) anytime.'

    if (activeProf) {
      els.profilesActiveBadge.hidden = false
      els.profilesActiveBadge.textContent = isAr ? `النشط: ${activeProf.name}` : `Active: ${activeProf.name}`
    } else {
      els.profilesActiveBadge.hidden = true
      els.profilesActiveBadge.textContent = ''
    }

    if (list.length === 0) {
      els.profileSelect.innerHTML = `<option value="">${esc(isAr ? 'لا توجد ملفات محفوظة بعد' : 'No saved profiles yet')}</option>`
    } else {
      els.profileSelect.innerHTML = list
        .map((p) => {
          const tag = isBuiltInProfile(p) ? (isAr ? ' · مدمج' : ' · Built-in') : ''
          return `<option value="${esc(p.id)}"${p.id === currentId ? ' selected' : ''}>${esc(p.name + tag)}</option>`
        })
        .join('')
    }

    els.profileApplyBtn.textContent = isAr ? 'تطبيق' : 'Apply'
    els.profileSaveBtn.textContent = isAr ? 'حفظ جديد' : 'Save New'
    els.profileUpdateBtn.textContent = isAr ? 'تحديث النشط' : 'Update Current'
    els.profileRenameBtn.textContent = isAr ? 'إعادة تسمية' : 'Rename'
    els.profileDeleteBtn.textContent = isAr ? 'حذف' : 'Delete'
    els.profileUndoBtn.textContent = isAr ? 'تراجع' : 'Undo'
    els.profileExportBtn.textContent = isAr ? 'تصدير' : 'Export'
    els.profileImportBtn.textContent = isAr ? 'استيراد' : 'Import'

    els.profileSelect.disabled = profileBusy || list.length === 0
    els.profileApplyBtn.disabled = profileBusy || !currentId
    els.profileSaveBtn.disabled = profileBusy
    els.profileUpdateBtn.disabled = profileBusy || !activeProf || activeLocked
    els.profileRenameBtn.disabled = profileBusy || !selected || locked
    els.profileDeleteBtn.disabled = profileBusy || !selected || locked
    els.profileUndoBtn.disabled = profileBusy || !profilesState.hasUndoSnapshot
    els.profileExportBtn.disabled = profileBusy || !selected
    els.profileImportBtn.disabled = profileBusy

    if (profileActionMode === 'save' || profileActionMode === 'rename') {
      const isRename = profileActionMode === 'rename'
      els.profileInlineSlot.innerHTML = `
        <div class="gfx-profile-inline-form" style="margin-top:8px;">
          <input type="text" class="gfx-search-input" id="gfxProfileNameInput" maxlength="80" placeholder="${esc(isAr ? 'اسم الملف…' : 'Profile name…')}" value="${esc(profileNameDraft)}" style="flex:1 1 200px;" />
          ${
            !isRename
              ? `<label class="vc-toggle" style="font-size:12px;">
                  <input type="checkbox" id="gfxProfileKeybindsCheck"${profileIncludeKeybinds ? ' checked' : ''} />
                  <span>${esc(isAr ? 'تضمين الأزرار' : 'Include keybinds')}</span>
                </label>`
              : ''
          }
          <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="gfxProfileInlineConfirm">${esc(isAr ? 'حفظ' : 'Save')}</button>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="gfxProfileInlineCancel">${esc(isAr ? 'إلغاء' : 'Cancel')}</button>
        </div>`
      const inputEl = els.profileInlineSlot.querySelector<HTMLInputElement>('#gfxProfileNameInput')
      inputEl?.addEventListener('input', () => {
        profileNameDraft = inputEl.value
      })
      els.profileInlineSlot.querySelector<HTMLInputElement>('#gfxProfileKeybindsCheck')?.addEventListener('change', (e) => {
        profileIncludeKeybinds = (e.currentTarget as HTMLInputElement).checked
      })
      els.profileInlineSlot.querySelector('#gfxProfileInlineCancel')?.addEventListener('click', () => {
        profileActionMode = 'none'
        renderProfilesSection()
      })
      els.profileInlineSlot.querySelector('#gfxProfileInlineConfirm')?.addEventListener('click', () => {
        const cleanName = profileNameDraft.trim()
        if (!cleanName) {
          showToast(isAr ? 'أدخل اسم الملف أولاً.' : 'Enter a profile name first.', 'warn')
          return
        }
        void (async () => {
          profileBusy = true
          renderProfilesSection()
          try {
            if (isRename && selected) {
              await invoke<UserProfile>('rename_profile', { id: selected.id, newName: cleanName })
              showToast(isAr ? 'تمت إعادة تسمية الملف.' : 'Profile renamed.', 'ok')
            } else {
              const saved = await invoke<UserProfile>('save_profile', {
                name: cleanName,
                id: null,
                includeKeybinds: profileIncludeKeybinds,
              })
              selectedProfileId = saved.id
              showToast(isAr ? 'تم حفظ الملف الجديد.' : 'Profile saved.', 'ok')
            }
            profileActionMode = 'none'
            await refreshProfiles()
          } catch (err) {
            showToast(String(err), 'danger')
          } finally {
            profileBusy = false
            if (!disposed) renderProfilesSection()
          }
        })()
      })
    } else if (profileActionMode === 'delete' && selected) {
      els.profileInlineSlot.innerHTML = `
        <div class="vc-banner is-danger" style="margin-top:8px;display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
          <span>${isAr ? `تأكيد حذف الملف "${esc(selected.name)}"؟` : `Delete profile "${esc(selected.name)}"? This cannot be undone.`}</span>
          <div class="vc-row" style="gap:6px;">
            <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="gfxProfileDeleteConfirm">${esc(isAr ? 'تأكيد الحذف' : 'Confirm Delete')}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="gfxProfileInlineCancel">${esc(isAr ? 'إلغاء' : 'Cancel')}</button>
          </div>
        </div>`
      els.profileInlineSlot.querySelector('#gfxProfileInlineCancel')?.addEventListener('click', () => {
        profileActionMode = 'none'
        renderProfilesSection()
      })
      els.profileInlineSlot.querySelector('#gfxProfileDeleteConfirm')?.addEventListener('click', () => {
        void (async () => {
          profileBusy = true
          renderProfilesSection()
          try {
            await invoke('delete_profile', { id: selected.id })
            if (selectedProfileId === selected.id) selectedProfileId = ''
            profileActionMode = 'none'
            await refreshProfiles()
            showToast(isAr ? 'تم حذف الملف.' : 'Profile deleted.', 'ok')
          } catch (err) {
            showToast(String(err), 'danger')
          } finally {
            profileBusy = false
            if (!disposed) renderProfilesSection()
          }
        })()
      })
    } else {
      els.profileInlineSlot.innerHTML = ''
    }
  }

  const refreshProfiles = async () => {
    try {
      const res = await invoke<ProfileListResult>('list_profiles')
      if (disposed) return
      profilesState = res
      if (selectedProfileId && !res.profiles.some((p) => p.id === selectedProfileId)) {
        selectedProfileId = ''
      }
      if (!selectedProfileId && res.activeProfile) {
        selectedProfileId = res.activeProfile
      }
      renderProfilesSection()
    } catch {
      // Ignore outside Tauri runtime
    }
  }

  const syncAfterProfileApply = async (result: ProfileApplyResult) => {
    const l = result.profile?.launcher
    if (l) {
      const nextLaunch = { ...ctx.config.launch }
      if (l.console) nextLaunch.console = l.console
      if (l.resolution) nextLaunch.resolution = l.resolution
      if (l.dlssPreset) nextLaunch.dlssPreset = l.dlssPreset
      if (l.rt) nextLaunch.rt = l.rt
      if (l.frameGenerator && ['auto', 'dlss', 'fsr', 'mvfg', 'ditto', 'xess', 'skodar'].includes(l.frameGenerator)) {
        nextLaunch.frameGenerator = l.frameGenerator as Config['launch']['frameGenerator']
      }
      ctx.setConfig({
        ...ctx.config,
        activeProfile: result.profile.id,
        autoTuneMode: 'profile',
        launch: nextLaunch,
      })
    }
    const nextLmb = await invoke<LmbStateDto>('lmb_get_state')
    if (disposed) return
    lmbState = nextLmb
    patchState(nextLmb)
    await refreshProfiles()
  }

  els.profileSelect.addEventListener('change', () => {
    selectedProfileId = els.profileSelect.value
    profileActionMode = 'none'
    renderProfilesSection()
  })

  els.profileApplyBtn.addEventListener('click', () => {
    const id = selectedProfileId || profilesState.activeProfile || ''
    if (!id || profileBusy) return
    const isAr = getLang() === 'ar'
    void (async () => {
      profileBusy = true
      renderProfilesSection()
      try {
        const res = await invoke<ProfileApplyResult>('apply_profile', { id })
        await syncAfterProfileApply(res)
        if (res.warnings?.length) {
          showToast(res.warnings.join(' · '), 'warn')
        } else {
          showToast(isAr ? `تم تطبيق الملف: ${res.profile.name}` : `Applied profile: ${res.profile.name}`, 'ok')
        }
      } catch (err) {
        showToast(String(err), 'danger')
      } finally {
        profileBusy = false
        if (!disposed) renderProfilesSection()
      }
    })()
  })

  els.profileSaveBtn.addEventListener('click', () => {
    profileActionMode = profileActionMode === 'save' ? 'none' : 'save'
    profileNameDraft = ''
    profileIncludeKeybinds = true
    renderProfilesSection()
  })

  els.profileUpdateBtn.addEventListener('click', () => {
    const id = profilesState.activeProfile || ''
    const existing = profilesState.profiles.find((p) => p.id === id)
    if (!id || !existing || isBuiltInProfile(existing) || profileBusy) return
    const isAr = getLang() === 'ar'
    void (async () => {
      profileBusy = true
      renderProfilesSection()
      try {
        await invoke<UserProfile>('save_profile', {
          name: existing.name,
          id,
          includeKeybinds: existing.includeKeybinds ?? true,
        })
        await refreshProfiles()
        showToast(isAr ? 'تم تحديث الملف النشط.' : 'Active profile updated.', 'ok')
      } catch (err) {
        showToast(String(err), 'danger')
      } finally {
        profileBusy = false
        if (!disposed) renderProfilesSection()
      }
    })()
  })

  els.profileRenameBtn.addEventListener('click', () => {
    const selected = profilesState.profiles.find((p) => p.id === selectedProfileId)
    if (!selected || isBuiltInProfile(selected)) return
    profileActionMode = profileActionMode === 'rename' ? 'none' : 'rename'
    profileNameDraft = selected.name
    renderProfilesSection()
  })

  els.profileDeleteBtn.addEventListener('click', () => {
    const selected = profilesState.profiles.find((p) => p.id === selectedProfileId)
    if (!selected || isBuiltInProfile(selected)) return
    profileActionMode = profileActionMode === 'delete' ? 'none' : 'delete'
    renderProfilesSection()
  })

  els.profileUndoBtn.addEventListener('click', () => {
    if (!profilesState.hasUndoSnapshot || profileBusy) return
    const isAr = getLang() === 'ar'
    void (async () => {
      profileBusy = true
      renderProfilesSection()
      try {
        const res = await invoke<ProfileApplyResult>('undo_last_profile_switch')
        await syncAfterProfileApply(res)
        showToast(isAr ? 'تمت استعادة الإعدادات السابقة.' : 'Previous profile restored.', 'ok')
      } catch (err) {
        showToast(String(err), 'danger')
      } finally {
        profileBusy = false
        if (!disposed) renderProfilesSection()
      }
    })()
  })

  els.profileExportBtn.addEventListener('click', () => {
    const selected = profilesState.profiles.find((p) => p.id === selectedProfileId)
    if (!selected || profileBusy) return
    const isAr = getLang() === 'ar'
    void (async () => {
      const destPath = await save({
        defaultPath: `${selected.name.replace(/[^\w.-]+/g, '_')}.json`,
        filters: [{ name: 'JSON', extensions: ['json'] }],
      })
      if (typeof destPath !== 'string' || !destPath) return
      profileBusy = true
      renderProfilesSection()
      try {
        await invoke('export_profile', { id: selected.id, destPath })
        showToast(isAr ? 'تم تصدير الملف بنجاح.' : 'Profile exported.', 'ok')
      } catch (err) {
        showToast(String(err), 'danger')
      } finally {
        profileBusy = false
        if (!disposed) renderProfilesSection()
      }
    })()
  })

  els.profileImportBtn.addEventListener('click', () => {
    if (profileBusy) return
    const isAr = getLang() === 'ar'
    void (async () => {
      const srcPath = await open({
        multiple: false,
        directory: false,
        filters: [{ name: 'JSON', extensions: ['json'] }],
      })
      if (typeof srcPath !== 'string' || !srcPath) return
      profileBusy = true
      renderProfilesSection()
      try {
        const imported = await invoke<UserProfile>('import_profile', { srcPath })
        selectedProfileId = imported.id
        await refreshProfiles()
        showToast(isAr ? `تم استيراد الملف: ${imported.name}` : `Imported profile: ${imported.name}`, 'ok')
      } catch (err) {
        showToast(String(err), 'danger')
      } finally {
        profileBusy = false
        if (!disposed) renderProfilesSection()
      }
    })()
  })

  els.searchInput.addEventListener('input', () => {
    searchQuery = els.searchInput.value
    patchFilterAndTabVisibility()
  })

  els.headerResetBtn.addEventListener('click', () => {
    void resetToRecommendedOrPreset()
  })

  els.resetPresetBtn.addEventListener('click', () => {
    void resetToRecommendedOrPreset()
  })

  renderProfilesSection()

  // Initial load
  void (async () => {
    try {
      const [hwResult, stateResult, profilesResult] = await Promise.allSettled([
        invoke<Hardware>('hardware_info'),
        invoke<LmbStateDto>('lmb_get_state'),
        invoke<ProfileListResult>('list_profiles'),
      ])
      if (disposed) return
      if (hwResult.status === 'fulfilled') {
        hw = hwResult.value
      }
      hwPending = false
      if (profilesResult.status === 'fulfilled' && profilesResult.value) {
        profilesState = profilesResult.value
        if (!selectedProfileId && profilesState.activeProfile) {
          selectedProfileId = profilesState.activeProfile
        }
        renderProfilesSection()
      }
      if (stateResult.status === 'fulfilled') {
        lmbState = stateResult.value
        patchState(lmbState)
      } else {
        showToast(String(stateResult.reason), 'danger')
      }
    } catch (err) {
      if (!disposed) {
        hwPending = false
        showToast(String(err), 'danger')
      }
    }
  })()

  return () => {
    disposed = true
    if (toastTimer) window.clearTimeout(toastTimer)
  }
}
