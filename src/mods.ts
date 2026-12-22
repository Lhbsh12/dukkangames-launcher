import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import { icons } from './controls'
import { getLang, t } from './i18n/index'
import type { Config } from './types'
import './styles/mods.css'

export type ManagedOwner = 'mod_engine'

export interface ModRow {
  name: string
  path: string
  kind: 'dll' | 'asi'
  size: number
  enabled: boolean
  position: number | null
  managedBy: ManagedOwner | null
}

export interface ModList {
  dir: string
  allOff: boolean
  envOff: boolean
  gameFolder: string | null
  mods: ModRow[]
}

export interface CatalogModView {
  id: string
  fileName: string
  layout: string
  stripPrefix: string
  category: string
  version: string
  author: string
  license: string
  sourceUrl: string
  delivery: string
  downloadUrl?: string | null
  sha256?: string | null
  sizeBytes?: number | null
  requiresEngines: string[]
  exclusiveGroup?: string | null
  hotkeyEn: string
  hotkeyAr: string
  arabicStatus: string
  nameEn: string
  nameAr: string
  descEn: string
  descAr: string
  installed: boolean
  enabled: boolean
  installedVersion?: string | null
  updateAvailable: boolean
}

export interface CatalogSnapshot {
  catalogVersion: string
  source: string
  warning?: string | null
  mods: CatalogModView[]
  activeEngines: string[]
}

export interface BuiltinMenuStatus {
  id: string
  displayName: string
  asiName: string
  hotkey: string
  available: boolean
  installed: boolean
  enabled: boolean
  sha256Ok: boolean
  conflictGroup: string
  arabicStatus: string
  requiresViseHost: boolean
}

export interface BuiltinMenuSetResult {
  menus: BuiltinMenuStatus[]
  conflictSwitched: string | null
  warnings: string[]
}

export type HealthStatus = 'ok' | 'degraded' | 'failed' | 'pending'

export interface ModHealthIssue {
  severity: string
  source: string
  line: string
}

export interface ModHealthEntry {
  id: string
  status: HealthStatus
  launchSessionId: string
  issues: ModHealthIssue[]
  lastCheckedUnixMs: number
}

export interface HealthReport {
  launchSessionId: string
  preflightOk: boolean
  preflightIssues: ModHealthIssue[]
  mods: ModHealthEntry[]
}

export interface CatalogProgressPayload {
  id: string
  downloaded: number
  total: number
  phase: string
}

export interface MountModsOptions {
  container: HTMLElement
  getConfig: () => Config
  onNotice?: (message: string, isError?: boolean) => void
  onConfigPatch?: (patch: Partial<Config>) => void
  onCountChange?: (enabledCount: number, totalUserMods: number, allOff: boolean) => void
  onBusyChange?: (busy: boolean) => void
  initialHealthSession?: { id: string; startUnixMs: number; exited: boolean } | null
}

export interface ModsViewController {
  refresh(): Promise<void>
  unmount(): void
  onPlayStart?: (launchSessionId: string, launchStartUnixMs: number) => void
  onGameExit?: () => void
}

const HIDDEN_ENGINE_NAMES = new Set([
  'xinput1_4.dll',
  'vise-luau.asi',
  'vicehook.dll',
  'vise_core.dll',
])

const CATALOG_CATEGORIES = [
  'all',
  'installed',
  'trainer',
  'economy',
  'career',
  'gameplay',
  'vehicles',
  'camera',
  'character',
  'visuals',
  'audio',
  'fun',
  'utility',
] as const

type CatalogCategory = (typeof CATALOG_CATEGORIES)[number]

const ICON_CHEVRON_UP =
  '<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m4.5 9.8 3.5-3.6 3.5 3.6"/></svg>'

function esc(value: unknown): string {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]!)
}

function baseName(path: string): string {
  const clean = path.replace(/[\\/]+$/, '')
  return clean.split(/[\\/]/).pop() || clean
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return (bytes / 1024 ** 3).toFixed(1).replace(/\.0$/, '') + '\u00A0GiB'
  if (bytes >= 1024 ** 2) return (bytes / 1024 ** 2).toFixed(1).replace(/\.0$/, '') + '\u00A0MiB'
  if (bytes >= 1024) return Math.round(bytes / 1024) + '\u00A0KiB'
  return bytes + '\u00A0B'
}

export async function fetchModList(config: Config): Promise<ModList> {
  return invoke<ModList>('mods_list', { config })
}

export async function isEnvModsOff(config: Config): Promise<boolean> {
  try {
    const list = await fetchModList(config)
    return list.envOff
  } catch {
    return false
  }
}

export function mountModsView(options: MountModsOptions): ModsViewController {
  const { container, getConfig, onNotice, onCountChange, onBusyChange, initialHealthSession } = options

  let modList: ModList | undefined
  let builtinMenus: BuiltinMenuStatus[] = []
  let builtinError: string | undefined
  let catalog: CatalogSnapshot | undefined
  let catalogError: string | undefined
  let modsError: string | undefined
  let busy = false
  let pendingRefresh = false
  let pickingMod = false
  let pendingReplace: string | undefined
  let modsRequest = 0
  let builtinRequest = 0
  let catalogRequest = 0
  let healthRequest = 0
  let unmounted = false
  let activeCategory: CatalogCategory = 'all'
  let searchQuery = ''
  let activeLaunchSessionId: string | undefined
  let activeLaunchStartUnixMs: number | undefined
  let healthPending = false
  let healthChecked = false
  let healthInFlightSessionId: string | undefined
  let healthCompletedSessionId: string | undefined
  const healthByModId = new Map<string, ModHealthEntry>()
  const installingIds = new Set<string>()
  const progressById = new Map<string, CatalogProgressPayload>()
  let unlistenProgress: UnlistenFn | undefined
  let toastTimer: number | undefined
  let toastMessage = ''
  let toastIsError = false
  const TOAST_HOST_ID = 'mods-toast-host'

  function isBusy(): boolean {
    return busy
  }

  function applyBusyInPlace(next: boolean): void {
    const stack = container.querySelector<HTMLElement>('.mods-stack')
    if (stack) stack.classList.toggle('is-busy', next)
    const locked = next || !modList || !!modList.gameFolder
    container
      .querySelectorAll<HTMLInputElement | HTMLButtonElement>(
        '[data-builtin-toggle], [data-catalog-toggle], [data-catalog-install], [data-catalog-remove], [data-mod-toggle], [data-mod-remove], [data-mod-move], [data-mods-clean-toggle], [data-mods-action="all-off"], [data-mods-action="add"], [data-mods-action="replace-confirm"]',
      )
      .forEach(el => {
        if (next) {
          el.dataset.prevDisabled = el.disabled ? '1' : '0'
          el.disabled = true
        } else {
          if (el.dataset.prevDisabled === '0' && !locked) el.disabled = false
          else if (locked) el.disabled = true
          delete el.dataset.prevDisabled
        }
      })
    const refreshBtn = container.querySelector<HTMLButtonElement>('[data-mods-action="refresh"]')
    if (refreshBtn) refreshBtn.disabled = next
  }

  function setBusy(next: boolean): void {
    if (busy === next) return
    busy = next
    applyBusyInPlace(next)
    onBusyChange?.(next)
  }

  function clearToastHost(): void {
    if (toastTimer !== undefined) {
      window.clearTimeout(toastTimer)
      toastTimer = undefined
    }
    toastMessage = ''
    document.getElementById(TOAST_HOST_ID)?.remove()
  }

  function showToast(message: string, isError = false): void {
    if (unmounted) return
    toastMessage = message
    toastIsError = isError
    let host = document.getElementById(TOAST_HOST_ID)
    if (!message) {
      host?.remove()
      return
    }
    if (!host) {
      host = document.createElement('div')
      host.id = TOAST_HOST_ID
      host.className = 'mods-toast-host'
      document.body.appendChild(host)
    }
    const isAr = getLang() === 'ar'
    host.dir = isAr ? 'rtl' : 'ltr'
    host.innerHTML = `<div class="mods-toast${toastIsError ? ' is-error' : ''}" role="${toastIsError ? 'alert' : 'status'}" aria-live="${toastIsError ? 'assertive' : 'polite'}"><span class="mods-toast-text" dir="auto">${esc(toastMessage)}</span><button type="button" class="mods-toast-close" aria-label="${esc(isAr ? 'إغلاق' : 'Dismiss')}">✕</button></div>`
    host.querySelector('.mods-toast-close')?.addEventListener('click', () => clearToastHost())
    if (toastTimer !== undefined) window.clearTimeout(toastTimer)
    toastTimer = window.setTimeout(() => {
      clearToastHost()
    }, isError ? 6500 : 3800)
  }

  function notify(message: string, isError = false): void {
    showToast(message, isError)
    onNotice?.(message, isError)
  }

  function healthStatusLabel(status: HealthStatus): string {
    switch (status) {
      case 'ok':
        return t('mods.healthOk')
      case 'degraded':
        return t('mods.healthDegraded')
      case 'failed':
        return t('mods.healthFailed')
      case 'pending':
      default:
        return t('mods.healthPending')
    }
  }

  function getModHealthEntry(id: string): ModHealthEntry | undefined {
    const entry = healthByModId.get(id.toLowerCase())
    if (!entry) return undefined
    if (activeLaunchSessionId && entry.launchSessionId !== activeLaunchSessionId) return undefined
    return entry
  }

  function renderHealthMarkup(id: string, isActive: boolean): string {
    const entry = getModHealthEntry(id)
    let status: HealthStatus
    if (healthPending && isActive) {
      status = 'pending'
    } else if (entry) {
      status = entry.status
    } else if (healthChecked && isActive) {
      status = 'ok'
    } else {
      return ''
    }
    const issues = entry && !healthPending ? entry.issues : []
    const badge = `<span class="mods-health-badge is-${esc(status)}">${esc(healthStatusLabel(status))}</span>`
    if (issues.length === 0) {
      return `<div class="mods-health-wrap" data-health-mod="${esc(id)}">${badge}</div>`
    }
    const items = issues
      .map(
        issue =>
          `<li class="mods-health-issue is-${esc(issue.severity || 'degraded')}"><span class="mods-health-source"><bdi dir="ltr">${esc(issue.source)}</bdi></span><code class="mods-health-line" dir="ltr">${esc(issue.line)}</code></li>`,
      )
      .join('')
    return `
      <div class="mods-health-wrap" data-health-mod="${esc(id)}">
        ${badge}
        <details class="mods-health-details">
          <summary>${esc(t('mods.healthDetailsToggle'))} (${issues.length})</summary>
          <ul class="mods-health-issues">${items}</ul>
        </details>
      </div>`
  }

  function updateHealthBadgesInPlace(): void {
    const nodes = container.querySelectorAll<HTMLElement>('[data-health-slot]')
    nodes.forEach(slot => {
      const id = slot.dataset.healthSlot
      const isActive = slot.dataset.healthActive === '1'
      if (!id) return
      slot.innerHTML = renderHealthMarkup(id, isActive)
    })
  }

  function renderBuiltinCard(menu: BuiltinMenuStatus, locked: boolean, envOff: boolean): string {
    const isAr = getLang() === 'ar'
    const safeId = esc(menu.id)
    const displayName = menu.displayName || menu.id
    const cardLocked = locked || !menu.available
    const lockAttr = cardLocked ? 'disabled' : ''
    const lockTitle = isBusy() ? ` title="${esc(t('mods.busyLockNote'))}"` : ''
    const dotClass = !menu.enabled ? 'hollow' : envOff ? 'warn' : 'ok'
    const hotkeyBadge = menu.hotkey
      ? `<span class="mods-hotkey-badge" dir="auto">${esc(isAr ? 'الاختصار:' : 'Hotkey:')} <bdi dir="ltr">${esc(menu.hotkey)}</bdi></span>`
      : ''
    const oneActiveBadge = menu.conflictGroup
      ? `<span class="mods-excl-badge${menu.enabled ? ' is-active' : ' is-peer'}">${esc(isAr ? 'قائمة واحدة نشطة' : 'One active at a time')}</span>`
      : ''
    const plainDesc = menu.available
      ? (isAr ? 'قائمة مدمجة اختيارية — معطّلة افتراضياً.' : 'Optional built-in menu — off by default.')
      : (isAr ? 'غير متوفرة في هذا الإصدار.' : 'Not available in this build.')

    return `
      <article class="mods-builtin-card${menu.enabled ? ' is-enabled' : ''}${!menu.available ? ' is-unavailable' : ''}" data-builtin-card="${safeId}">
        <div class="mods-card-head">
          <div class="mods-card-title-group">
            <div class="mods-title-line">
              <span class="dot ${dotClass}"></span>
              <h3 class="mods-name" dir="auto">${esc(displayName)}</h3>
            </div>
            <div class="mods-catalog-badges">
              <span class="mods-local-badge">${esc(isAr ? 'مدمج' : 'Built-in')}</span>
              ${oneActiveBadge}
              ${hotkeyBadge}
            </div>
          </div>
          <label class="switch"${lockTitle}>
            <input type="checkbox" data-builtin-toggle="${safeId}" aria-label="${esc(t('mods.enableAria', { name: displayName }))}" ${menu.enabled ? 'checked' : ''} ${lockAttr}>
            <span class="switch-track"></span>
          </label>
        </div>
        <p class="mods-detail">${esc(plainDesc)}</p>
        <div data-health-slot="${esc(menu.id)}" data-health-active="${menu.enabled ? '1' : '0'}">${renderHealthMarkup(menu.id, menu.enabled)}</div>
      </article>`
  }

  function modDisplayName(mod: CatalogModView): string {
    return getLang() === 'ar' ? mod.nameAr : mod.nameEn
  }

  function modDescription(mod: CatalogModView): string {
    return getLang() === 'ar' ? mod.descAr : mod.descEn
  }

  function modHotkey(mod: CatalogModView): string {
    return getLang() === 'ar' ? mod.hotkeyAr : mod.hotkeyEn
  }

  function getInstalledCatalogFileNames(): Set<string> {
    const set = new Set<string>()
    if (!catalog) return set
    for (const mod of catalog.mods) {
      if (mod.installed) set.add(mod.fileName.toLowerCase())
    }
    return set
  }

  function getVisibleUserMods(list: ModList | undefined): ModRow[] {
    if (!list) return []
    const catalogFiles = getInstalledCatalogFileNames()
    const builtinFiles = new Set(builtinMenus.map(m => m.asiName.toLowerCase()))
    return list.mods.filter(mod => {
      if (mod.managedBy !== null) return false
      const lower = mod.name.toLowerCase()
      if (HIDDEN_ENGINE_NAMES.has(lower)) return false
      if (builtinFiles.has(lower)) return false
      if (catalogFiles.has(lower)) return false
      return true
    })
  }

  function emitCounts(): void {
    if (!modList) return
    const customMods = getVisibleUserMods(modList)
    const builtinInstalled = builtinMenus.filter(m => m.installed || m.enabled)
    const builtinEnabled = builtinInstalled.filter(m => m.enabled).length
    const catalogInstalled = catalog ? catalog.mods.filter(m => m.installed) : []
    const catalogEnabled = catalogInstalled.filter(m => m.enabled).length
    const customEnabled = customMods.filter(m => m.enabled).length
    onCountChange?.(
      builtinEnabled + catalogEnabled + customEnabled,
      builtinInstalled.length + catalogInstalled.length + customMods.length,
      modList.allOff || modList.envOff,
    )
  }

  function matchesCategory(mod: CatalogModView, cat: CatalogCategory): boolean {
    if (cat === 'all') return true
    if (cat === 'installed') return mod.installed
    return mod.category === cat
  }

  function matchesSearch(mod: CatalogModView, query: string): boolean {
    if (!query) return true
    const q = query.toLowerCase()
    return (
      mod.nameEn.toLowerCase().includes(q) ||
      mod.nameAr.toLowerCase().includes(q) ||
      mod.descEn.toLowerCase().includes(q) ||
      mod.descAr.toLowerCase().includes(q) ||
      mod.author.toLowerCase().includes(q) ||
      mod.fileName.toLowerCase().includes(q)
    )
  }

  function getFilteredCatalogMods(): CatalogModView[] {
    if (!catalog) return []
    const q = searchQuery.trim()
    return catalog.mods.filter(mod => matchesCategory(mod, activeCategory) && matchesSearch(mod, q))
  }

  function countForCategory(cat: CatalogCategory): number {
    if (!catalog) return 0
    return catalog.mods.filter(mod => matchesCategory(mod, cat)).length
  }

  function phaseLabel(phase: string): string {
    switch (phase.toLowerCase()) {
      case 'downloading':
      case 'download':
        return t('mods.catalog.phaseDownloading')
      case 'extracting':
      case 'extract':
        return t('mods.catalog.phaseExtracting')
      case 'verifying':
      case 'verify':
        return t('mods.catalog.phaseVerifying')
      case 'installing':
      case 'install':
        return t('mods.catalog.phaseInstalling')
      default:
        return phase || t('mods.catalog.installingLabel')
    }
  }

  function conflictBadgeLabel(group: string): string {
    switch (group) {
      case 'mod-menu':
        return t('mods.catalog.badges.conflictTrainer')
      case 'music-radio':
        return t('mods.catalog.badges.conflictRadio')
      case 'ride-job':
        return t('mods.catalog.badges.conflictRideJob')
      default:
        return t('mods.catalog.badges.conflictDefault')
    }
  }

  function modImpactTag(mod: CatalogModView): { cls: string; label: string } {
    const isAr = getLang() === 'ar'
    const bytes = mod.sizeBytes ?? 0
    if (mod.category === 'visuals' || mod.category === 'camera' || bytes >= 5 * 1024 * 1024) {
      return { cls: 'is-heavy', label: isAr ? 'تأثير عالٍ' : 'High' }
    }
    if (mod.category === 'trainer' || mod.category === 'vehicles' || mod.category === 'gameplay' || bytes >= 512 * 1024) {
      return { cls: 'is-medium', label: isAr ? 'متوسط' : 'Med' }
    }
    return { cls: 'is-light', label: isAr ? 'خفيف' : 'Light' }
  }

  function renderProgressMarkup(id: string): string {
    const progress = progressById.get(id)
    const hasTotal = progress && progress.total > 0
    const pct = hasTotal ? Math.min(100, Math.round((progress.downloaded / progress.total) * 100)) : 0
    const label = progress ? phaseLabel(progress.phase) : t('mods.catalog.installingLabel')
    const detail = hasTotal
      ? `${pct}% · ${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}`
      : progress && progress.downloaded > 0
        ? formatBytes(progress.downloaded)
        : ''
    const widthPct = hasTotal ? pct : 35
    return `
      <div class="mods-progress" data-catalog-progress="${esc(id)}">
        <div class="mods-progress-track">
          <div class="mods-progress-fill" style="width:${widthPct}%"></div>
        </div>
        <div class="mods-progress-label">
          <span>${esc(label)}</span>
          ${detail ? `<span class="mods-ltr">${esc(detail)}</span>` : ''}
        </div>
      </div>`
  }

  function renderCatalogCard(mod: CatalogModView, locked: boolean, envOff: boolean): string {
    const isAr = getLang() === 'ar'
    const safeId = esc(mod.id)
    const popoverId = `mod-info-${mod.id.replace(/[^a-zA-Z0-9_-]/g, '-')}`
    const name = modDisplayName(mod)
    const desc = modDescription(mod)
    const hotkey = modHotkey(mod)
    const showHotkey = Boolean(hotkey && hotkey !== '—')
    const isInstalling = installingIds.has(mod.id)
    const cardLocked = locked || isBusy() || isInstalling
    const lockAttr = cardLocked ? 'disabled' : ''
    const lockTitle = isBusy() ? ` title="${esc(t('mods.busyLockNote'))}"` : ''
    const dotClass = !mod.installed || !mod.enabled ? 'hollow' : envOff ? 'warn' : 'ok'
    const sizeText = mod.sizeBytes && mod.sizeBytes > 0 ? formatBytes(mod.sizeBytes) : ''
    const conflictHtml = mod.exclusiveGroup
      ? `<span class="mods-badge-conflict">${esc(conflictBadgeLabel(mod.exclusiveGroup))}</span>`
      : ''
    const updateBadge = mod.installed && mod.updateAvailable
      ? `<span class="mods-badge-update">${esc(t('mods.catalog.badges.updateAvailable'))}</span>`
      : ''
    const impact = modImpactTag(mod)
    const versionText = `v${mod.installed && mod.installedVersion ? mod.installedVersion : mod.version}`
    const sourceBtn = mod.sourceUrl
      ? `<button type="button" class="btn sm ghost mods-source-btn" data-catalog-source="${esc(mod.sourceUrl)}">${esc(t('mods.catalog.sourceBtn'))}</button>`
      : ''
    const infoBtn = `<button type="button" class="mods-info-btn" popovertarget="${esc(popoverId)}" aria-label="${esc(isAr ? `معلومات عن ${name}` : `Info about ${name}`)}" title="${esc(isAr ? 'التفاصيل والمصدر' : 'Details & Source')}">ⓘ</button>`

    let actionsHtml: string
    if (mod.installed) {
      const updateBtn = mod.updateAvailable
        ? `<button type="button" class="btn sm primary mods-mini-install" data-catalog-install="${safeId}" ${lockAttr}${lockTitle}>${esc(isInstalling ? t('mods.catalog.updatingLabel') : t('mods.catalog.updateBtn'))}</button>`
        : ''
      actionsHtml = `
        ${updateBtn}
        <button type="button" class="btn sm ghost mods-mini-rm" data-catalog-remove="${safeId}" title="${esc(t('mods.catalog.removeBtn'))}" aria-label="${esc(`${t('mods.catalog.removeBtn')} ${name}`)}" ${lockAttr}${lockTitle}>✕</button>
        <label class="switch mods-mini-switch"${lockTitle}>
          <input type="checkbox" data-catalog-toggle="${safeId}" aria-label="${esc(t('mods.enableAria', { name }))}" ${mod.enabled ? 'checked' : ''} ${lockAttr}>
          <span class="switch-track"></span>
        </label>`
    } else {
      actionsHtml = `
        <button type="button" class="btn sm primary mods-mini-install" data-catalog-install="${safeId}" ${lockAttr}${lockTitle}>${esc(isInstalling ? t('mods.catalog.installingLabel') : t('mods.catalog.installBtn'))}</button>`
    }

    const cardClasses = [
      'mods-catalog-card',
      'is-compact',
      mod.installed ? 'is-installed' : '',
      mod.installed && mod.enabled ? 'is-enabled' : '',
      isInstalling ? 'is-installing' : '',
    ].filter(Boolean).join(' ')

    const infoPopover = `
      <div id="${esc(popoverId)}" class="mods-info-popover" popover="auto" dir="${isAr ? 'rtl' : 'ltr'}">
        <div class="mods-info-pop-head">
          <strong dir="auto">${esc(name)}</strong>
          <button type="button" class="mods-info-close" popovertarget="${esc(popoverId)}" popovertargetaction="hide" aria-label="${esc(isAr ? 'إغلاق' : 'Close')}">✕</button>
        </div>
        <p class="mods-info-pop-desc" dir="auto">${esc(desc)}</p>
        <dl class="mods-info-dl">
          <div><dt>${esc(isAr ? 'المطوّر' : 'Author')}</dt><dd><bdi dir="auto">${esc(mod.author || '—')}</bdi></dd></div>
          <div><dt>${esc(isAr ? 'الإصدار' : 'Version')}</dt><dd><bdi dir="ltr">${esc(versionText)}</bdi></dd></div>
          <div><dt>${esc(isAr ? 'الحجم' : 'Size')}</dt><dd><bdi dir="ltr">${esc(sizeText || '—')}</bdi></dd></div>
          <div><dt>${esc(isAr ? 'الرخصة' : 'License')}</dt><dd><bdi dir="ltr">${esc(mod.license || '—')}</bdi></dd></div>
          ${showHotkey ? `<div><dt>${esc(isAr ? 'الاستخدام' : 'Control')}</dt><dd><bdi dir="ltr" class="ltr-isolate">${esc(hotkey)}</bdi></dd></div>` : ''}
        </dl>
        <div class="mods-info-pop-foot">
          <span class="mods-impact-badge ${impact.cls}">${esc(impact.label)}</span>
          ${sourceBtn}
        </div>
      </div>`

    return `
      <article class="${cardClasses}" data-catalog-card="${safeId}">
        <div class="mods-mini-top">
          <span class="dot ${dotClass}"></span>
          <h3 class="mods-name" dir="auto" title="${esc(name)}">${esc(name)}</h3>
          <span class="mods-impact-badge ${impact.cls}">${esc(impact.label)}</span>
          ${updateBadge}
          ${conflictHtml}
          ${infoBtn}
        </div>
        <div class="mods-mini-bottom">
          <p class="mods-catalog-desc is-single-line" dir="auto" title="${esc(desc)}">${esc(desc)}</p>
          <div class="mods-mini-actions">${actionsHtml}</div>
        </div>
        <div data-health-slot="${safeId}" data-health-active="${mod.installed && mod.enabled ? '1' : '0'}">${renderHealthMarkup(mod.id, mod.installed && mod.enabled)}</div>
        ${isInstalling ? renderProgressMarkup(mod.id) : ''}
        ${infoPopover}
      </article>`
  }

  function renderCatalogGridHtml(locked: boolean, envOff: boolean): string {
    if (catalogError && !catalog) {
      return `<div class="mods-empty-state">${esc(catalogError)}</div>`
    }
    if (!catalog) {
      return `<div class="mods-empty-state">${esc(t('mods.summaryReading'))}</div>`
    }
    const filtered = getFilteredCatalogMods()
    if (filtered.length === 0) {
      return `<div class="mods-empty-state">${esc(t('mods.catalog.emptyFilter'))}</div>`
    }
    return filtered.map(mod => renderCatalogCard(mod, locked, envOff)).join('')
  }

  function updateCatalogGridOnly(): void {
    const grid = container.querySelector<HTMLElement>('[data-catalog-grid]')
    if (!grid) return
    const locked = isBusy() || !modList || !!modList.gameFolder
    const envOff = !!modList?.envOff
    grid.innerHTML = renderCatalogGridHtml(locked, envOff)
  }

  function updateProgressNodeOnly(id: string): void {
    const card = container.querySelector<HTMLElement>(`[data-catalog-card="${CSS.escape(id)}"]`)
    if (!card) return
    const existing = card.querySelector<HTMLElement>('[data-catalog-progress]')
    const wrapper = document.createElement('div')
    wrapper.innerHTML = renderProgressMarkup(id)
    const next = wrapper.firstElementChild as HTMLElement | null
    if (!next) return
    if (existing) {
      existing.replaceWith(next)
    } else {
      const before = card.querySelector('[data-health-slot]') ?? card.querySelector('.mods-info-popover')
      if (before) card.insertBefore(next, before)
      else card.appendChild(next)
    }
  }

  function renderCallout(
    variant: 'neutral' | 'warn' | 'info' | 'replace',
    title: string,
    body: string,
    actions = '',
  ): string {
    const cls = variant === 'neutral' ? 'callout mods-callout' : `callout mods-callout is-${variant}`
    return `
      <div class="${cls}" role="note">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <p class="callout-text"><strong>${title}</strong> ${body}</p>
        </div>
        ${actions ? `<div class="callout-actions">${actions}</div>` : ''}
      </div>`
  }

  function renderCustomRow(mod: ModRow, enabledCustomCount: number, locked: boolean, envOff: boolean): string {
    const safeName = esc(mod.name)
    const sizeHtml = `<span class="mods-ltr">${esc(formatBytes(mod.size))}</span>`
    const lockAttr = locked ? 'disabled' : ''
    const lockTitle = isBusy() ? ` title="${esc(t('mods.busyLockNote'))}"` : ''
    const pos = mod.position ?? 0
    const dotClass = !mod.enabled ? 'hollow' : envOff ? 'warn' : 'ok'
    const detail = mod.enabled
      ? esc(t('mods.loadsPosition', { position: pos, total: enabledCustomCount }))
      : esc(t('mods.disabledDetail'))
    const orderBtns = mod.enabled
      ? `<button type="button" class="btn sm icon-only ghost" data-mod-move="${safeName}" data-mod-position="${pos - 1}"
           title="${esc(isBusy() ? t('mods.busyLockNote') : t('mods.moveEarlierTitle'))}" aria-label="${esc(t('mods.moveEarlierAria', { name: mod.name }))}" ${locked || pos <= 1 ? 'disabled' : ''}>${ICON_CHEVRON_UP}</button>
         <button type="button" class="btn sm icon-only ghost" data-mod-move="${safeName}" data-mod-position="${pos + 1}"
           title="${esc(isBusy() ? t('mods.busyLockNote') : t('mods.moveLaterTitle'))}" aria-label="${esc(t('mods.moveLaterAria', { name: mod.name }))}" ${locked || pos >= enabledCustomCount ? 'disabled' : ''}>${icons.chevron}</button>`
      : ''

    return `
      <article class="mods-row">
        <div class="mods-row-info">
          <div class="mods-title-line">
            <span class="dot ${dotClass}"></span>
            <h3 class="mods-name mods-ltr" title="${esc(mod.path)}"><bdi dir="ltr">${safeName}</bdi></h3>
            <span class="mods-kind-tag"><bdi dir="ltr">${esc(mod.kind.toUpperCase())}</bdi></span>
          </div>
          <p class="mods-detail">${detail} · ${sizeHtml}</p>
        </div>
        <div class="mods-actions">
          ${orderBtns}
          <button type="button" class="btn sm ghost" data-mod-remove="${safeName}" ${lockAttr}${lockTitle}>${esc(t('mods.removeBtn'))}</button>
          <label class="switch"${lockTitle}>
            <input type="checkbox" data-mod-toggle="${safeName}" aria-label="${esc(t('mods.enableAria', { name: mod.name }))}" ${mod.enabled ? 'checked' : ''} ${lockAttr}>
            <span class="switch-track"></span>
          </label>
        </div>
      </article>`
  }

  function render(): void {
    if (unmounted) return
    const scroller = container.closest<HTMLElement>('.workspace-scroll')
    const savedScrollTop = scroller ? scroller.scrollTop : 0
    const activeEl = document.activeElement
    const restoreSearchFocus =
      activeEl instanceof HTMLInputElement &&
      activeEl.dataset.catalogSearch === '1' &&
      container.contains(activeEl)
    const selectionStart = restoreSearchFocus ? activeEl.selectionStart : null
    const selectionEnd = restoreSearchFocus ? activeEl.selectionEnd : null

    const list = modList
    const locked = isBusy() || !list || !!list.gameFolder
    const customMods = getVisibleUserMods(list)
    const catalogInstalled = catalog ? catalog.mods.filter(m => m.installed) : []
    const enabledCatalogCount = catalogInstalled.filter(m => m.enabled).length
    const enabledCustomCount = customMods.filter(mod => mod.enabled).length
    const builtinInstalled = builtinMenus.filter(m => m.installed || m.enabled)
    const builtinEnabled = builtinInstalled.filter(m => m.enabled).length
    const totalEnabled = builtinEnabled + enabledCatalogCount + enabledCustomCount
    const off = !!list && (list.allOff || list.envOff)
    const isAr = getLang() === 'ar'

    let summary = modsError ? t('mods.summaryUnavailable') : t('mods.summaryReading')
    if (list) {
      if (list.envOff || list.allOff) {
        summary = isAr
          ? 'وضع الأداء النظيف — جميع المودات متوقفة'
          : 'Clean Performance — all mods off'
      } else {
        summary = isAr
          ? `المودات نشطة (${totalEnabled})`
          : `Mods Active (${totalEnabled})`
      }
    }

    const chipsHtml = CATALOG_CATEGORIES.map(cat => {
      const count = countForCategory(cat)
      const isActive = activeCategory === cat
      const label = t(`mods.catalog.categories.${cat}`)
      return `<button type="button" class="mods-chip${isActive ? ' is-active' : ''}" data-catalog-cat="${cat}" aria-pressed="${isActive ? 'true' : 'false'}">${esc(label)}${catalog ? ` <span class="mods-chip-count">${count}</span>` : ''}</button>`
    }).join('')

    const builtinErrorHtml = builtinError
      ? renderCallout('warn', esc(t('mods.builtinTitle')), esc(builtinError))
      : ''

    const builtinTitle = isAr ? 'القوائم المدمجة' : 'Built-in Menus'
    const builtinSub = isAr
      ? 'معطّلة افتراضياً؛ يمكنك تشغيل قائمة واحدة فقط في كل مرة.'
      : 'Off by default; only one menu can be active at a time.'
    const builtinSection = builtinMenus.length > 0 || builtinError
      ? `<section class="mods-section" aria-label="${esc(builtinTitle)}">
           <div class="mods-section-head">
             <h2 class="mods-section-title">${esc(builtinTitle)}</h2>
             <p class="mods-section-sub">${esc(builtinSub)}</p>
           </div>
           ${builtinErrorHtml}
           ${builtinMenus.length > 0 ? `<div class="mods-builtin-grid">${builtinMenus.map(menu => renderBuiltinCard(menu, locked, !!list?.envOff)).join('')}</div>` : ''}
         </section>`
      : ''

    const catalogTitle = isAr ? 'مكتبة المودات الموثّقة' : 'Verified Mod Library'
    const catalogErrorBannerHtml = catalogError && catalog
      ? renderCallout('warn', esc(catalogTitle), esc(catalogError))
      : ''

    const catalogWarningHtml = catalog?.warning
      ? renderCallout('info', esc(t('mods.catalog.warningFallback')), esc(catalog.warning))
      : ''

    const guideTitle = isAr ? 'كيفية إضافة المودات' : 'How to Add Mods'
    const guideWarning = isAr
      ? 'ليست كل المودات آمنة. المودات التي يضيفها المستخدم ليست من مسؤولية دكّان غيمز — احفظ نسخة احتياطية من تخزيناتك أولاً.'
      : "Not all mods are safe. Customer-added mods are not DukkanGames' responsibility — back up your saves first."

    const catalogSection = `
      <section class="mods-section" aria-label="${esc(catalogTitle)}">
        ${catalogErrorBannerHtml}
        ${catalogWarningHtml}
        <div class="mods-catalog-toolbar">
          <div class="mods-toolbar-top">
            <div class="mods-search">
              <input type="search" class="mods-search-input" data-catalog-search="1" value="${esc(searchQuery)}" placeholder="${esc(t('mods.catalog.searchPlaceholder'))}" aria-label="${esc(t('mods.catalog.searchAria'))}" />
            </div>
            <button type="button" class="btn sm ghost mods-guide-trigger" popovertarget="mods-guide-popover">${esc(guideTitle)} ⓘ</button>
          </div>
          <div class="mods-chip-row" role="group" aria-label="${esc(catalogTitle)}">
            ${chipsHtml}
          </div>
        </div>
        <div class="mods-catalog-grid" data-catalog-grid="1">
          ${renderCatalogGridHtml(locked, !!list?.envOff)}
        </div>
      </section>`

    const guidePopover = `
      <div id="mods-guide-popover" class="mods-info-popover is-wide" popover="auto" dir="${isAr ? 'rtl' : 'ltr'}">
        <div class="mods-info-pop-head">
          <strong>${esc(guideTitle)}</strong>
          <button type="button" class="mods-info-close" popovertarget="mods-guide-popover" popovertargetaction="hide" aria-label="${esc(isAr ? 'إغلاق' : 'Close')}">✕</button>
        </div>
        ${renderCallout('warn', '', esc(guideWarning))}
        <ol class="mods-guide-steps">
          <li><strong>${esc(isAr ? '1. احفظ نسخة احتياطية' : '1. Back up your saves')}</strong> ${esc(
            isAr
              ? 'قبل إضافة أي ملف خارجي، انسخ مجلد التخزينات إلى مكان آمن.'
              : 'Before importing any external file, copy your save folder somewhere safe.',
          )}</li>
          <li><strong>${esc(isAr ? '2. اختر ملفاً موثوقاً' : '2. Pick a trusted mod file')}</strong> ${esc(
            isAr
              ? 'استخدم زر "إضافة مود". يرفض المشغّل تلقائياً الملفات الخطرة (.exe / .bat / .ps1 / .cmd / .vbs) والمسارات والروابط غير الآمنة.'
              : 'Use the "Add Mod" button. The launcher blocks unsafe files (.exe / .bat / .ps1 / .cmd / .vbs), folder traversal, and redirected links automatically.',
          )}</li>
          <li><strong>${esc(isAr ? '3. حماية ملفات اللعبة' : '3. Protected game files')}</strong> ${esc(
            isAr
              ? 'يُمنع استبدال الملفات المحمية تلقائياً:'
              : 'These protected files and folders cannot be overwritten:',
          )} <code class="mods-ltr" dir="ltr">RTX40MFG*, mfg/, D3D12/, SDL3.dll, arabic/, saves/, bindings.ini, controls.ini, lmb.toml</code></li>
        </ol>
      </div>`

    let body = `${builtinSection}<section class="mods-list-card" aria-label="${esc(t('mods.listAriaLabel'))}"><div class="mods-empty-state">${esc(modsError ?? t('mods.summaryReading'))}</div></section>${guidePopover}`
    if (list) {
      const customTitle = isAr ? 'موداتي المخصصة' : 'My Custom Mods'
      const customSection = customMods.length > 0
        ? `<section class="mods-section" aria-label="${esc(customTitle)}">
             <h2 class="mods-section-title">${esc(customTitle)}</h2>
             <div class="mods-list-card">${customMods.map(mod => renderCustomRow(mod, enabledCustomCount, locked, list.envOff)).join('')}</div>
           </section>`
        : ''

      body = `${builtinSection}${catalogSection}${customSection}${guidePopover}`
    }

    const replaceName = pendingReplace ? baseName(pendingReplace) : ''
    const allOffBtnDisabled = locked || !!list?.allOff || !!list?.envOff

    container.innerHTML = `
      <div class="mods-stack${isBusy() ? ' is-busy' : ''}" dir="${isAr ? 'rtl' : 'ltr'}">
        <section class="mods-header-bar">
          <div class="mods-summary">
            <div class="mods-summary-top">
              <span class="card-title">${esc(isAr ? 'المودات' : 'Mods')}</span>
              <span class="readiness-pill"><span class="dot ${list && !off ? 'ok' : 'warn'}"></span><span>${esc(summary)}</span></span>
            </div>
            ${list ? `<div class="mods-dir"><span class="mods-dir-text" title="${esc(list.dir)}"><bdi dir="ltr">${esc(list.dir)}</bdi></span></div>` : ''}
          </div>
          <div class="mods-top-actions">
            <label class="mods-clean-toggle-wrap" title="${esc(isAr ? 'عند التفعيل لن يتم تشغيل أي مودات لتبقى اللعبة بأقصى سلاسة.' : 'When ON, no mods run — best baseline performance.')}">
              <span>${esc(isAr ? 'وضع الأداء النظيف' : 'Clean Performance')}</span>
              <span class="switch">
                <input type="checkbox" data-mods-clean-toggle="1" ${list?.allOff ? 'checked' : ''} ${locked ? 'disabled' : ''}>
                <span class="switch-track"></span>
              </span>
            </label>
            <button type="button" class="btn sm ghost" data-mods-action="all-off" ${allOffBtnDisabled ? 'disabled' : ''}>${esc(isAr ? 'إيقاف جميع المودات' : 'Turn Off All Mods')}</button>
            <button type="button" class="btn sm primary" data-mods-action="add" ${locked ? 'disabled' : ''}${isBusy() ? ` title="${esc(t('mods.busyLockNote'))}"` : ''}>${icons.upload}<span>${esc(isAr ? 'إضافة مود' : 'Add Mod')}</span></button>
            <button type="button" class="btn sm" data-mods-action="folder" title="${esc(isAr ? 'فتح مجلد المودات' : 'Open mods folder')}" ${list ? '' : 'disabled'}>${icons.folder}<span>${esc(isAr ? 'فتح مجلد المودات' : 'Open Mods Folder')}</span></button>
            <button type="button" class="btn sm" data-mods-action="refresh" ${isBusy() ? `disabled title="${esc(t('mods.busyLockNote'))}"` : ''}>${icons.refresh}<span>${esc(t('mods.refreshBtn'))}</span></button>
          </div>
        </section>
        ${list?.envOff ? renderCallout('warn', esc(t('mods.envOffTitle')), esc(t('mods.envOffBody'))) : ''}
        ${list && list.allOff && !list.envOff ? renderCallout('info', esc(t('mods.allOffTitle')), esc(t('mods.allOffBody'))) : ''}
        ${list?.gameFolder ? renderCallout('warn', esc(t('mods.readOnlyTitle')), esc(t('mods.readOnlyBody'))) : ''}
        ${pendingReplace ? renderCallout(
          'replace',
          esc(t('mods.replaceTitle', { name: '__NAME__' })).replace('__NAME__', () => `<bdi dir="ltr">${esc(replaceName)}</bdi>`),
          esc(t('mods.replaceBody')),
          `<button type="button" class="btn sm primary" data-mods-action="replace-confirm" ${locked ? 'disabled' : ''}>${esc(t('mods.replaceBtn'))}</button>
           <button type="button" class="btn sm ghost" data-mods-action="replace-cancel">${esc(t('mods.cancelBtn'))}</button>`,
        ) : ''}
        ${body}
      </div>`

    if (scroller) {
      scroller.scrollTop = savedScrollTop
    }

    if (restoreSearchFocus) {
      const nextInput = container.querySelector<HTMLInputElement>('[data-catalog-search="1"]')
      if (nextInput) {
        nextInput.focus()
        if (selectionStart !== null && selectionEnd !== null) {
          nextInput.setSelectionRange(selectionStart, selectionEnd)
        }
      }
    }
  }

  function clearStalePendingReplace(): void {
    if (!pendingReplace || !modList) return
    const lower = baseName(pendingReplace).toLowerCase()
    if (!modList.mods.some(mod => mod.managedBy === null && mod.name.toLowerCase() === lower)) {
      pendingReplace = undefined
    }
  }

  async function fetchHealthReport(sessionId: string, startUnixMs?: number): Promise<void> {
    if (healthInFlightSessionId === sessionId || healthCompletedSessionId === sessionId) return
    const reqId = ++healthRequest
    healthInFlightSessionId = sessionId
    try {
      const report = await invoke<HealthReport>('mod_catalog_health', {
        config: getConfig(),
        launchSessionId: sessionId,
        launchStartUnixMs: startUnixMs ?? null,
      })
      if (healthInFlightSessionId === sessionId) healthInFlightSessionId = undefined
      if (unmounted || reqId !== healthRequest || report.launchSessionId !== activeLaunchSessionId) return
      healthPending = false
      healthChecked = true
      healthCompletedSessionId = sessionId
      healthByModId.clear()
      for (const entry of report.mods) {
        healthByModId.set(entry.id.toLowerCase(), entry)
      }
      updateHealthBadgesInPlace()
    } catch (error) {
      if (healthInFlightSessionId === sessionId) healthInFlightSessionId = undefined
      if (unmounted || reqId !== healthRequest) return
      healthPending = false
      notify(String(error), true)
      updateHealthBadgesInPlace()
    }
  }

  async function refresh(forceRefresh = false): Promise<void> {
    if (isBusy()) {
      pendingRefresh = true
      return
    }
    const reqList = ++modsRequest
    const reqBuiltin = ++builtinRequest
    const reqCatalog = ++catalogRequest
    try {
      const config = getConfig()
      const [nextList, nextBuiltin, nextCatalog] = await Promise.all([
        fetchModList(config),
        invoke<BuiltinMenuStatus[]>('builtin_menus_list', { config }).catch(error => {
          builtinError = String(error)
          return undefined
        }),
        invoke<CatalogSnapshot>('mod_catalog_list', { config, forceRefresh }).catch(error => {
          catalogError = String(error)
          return undefined
        }),
      ])
      if (unmounted) return
      if (reqList === modsRequest) {
        modList = nextList
        modsError = undefined
        clearStalePendingReplace()
      }
      if (reqBuiltin === builtinRequest && nextBuiltin) {
        builtinMenus = nextBuiltin
        builtinError = undefined
      }
      if (reqCatalog === catalogRequest && nextCatalog) {
        catalog = nextCatalog
        catalogError = undefined
      }
      emitCounts()
    } catch (error) {
      if (unmounted || reqList !== modsRequest) return
      modList = undefined
      pendingReplace = undefined
      modsError = String(error)
      onCountChange?.(0, 0, true)
    }
    render()
  }

  async function refreshListOnly(): Promise<void> {
    if (unmounted) return
    const reqList = ++modsRequest
    try {
      const nextList = await fetchModList(getConfig())
      if (!unmounted && reqList === modsRequest) {
        modList = nextList
        modsError = undefined
        clearStalePendingReplace()
        emitCounts()
      }
    } catch (error) {
      if (!unmounted && reqList === modsRequest) {
        const msg = String(error)
        modsError = msg
        notify(msg, true)
      }
    }
  }

  function notifyAllOffAutoExited(): void {
    notify(
      getLang() === 'ar'
        ? 'تم إيقاف وضع الأداء النظيف تلقائياً لتفعيل المود.'
        : 'Clean Performance Mode turned off automatically so your mod can load.',
    )
  }

  async function exitAllOffIfActive(): Promise<boolean> {
    if (!modList?.allOff || modList.envOff) return false
    const next = await invoke<ModList>('mods_set_all_off', { config: getConfig(), off: false })
    if (!unmounted) {
      modList = next
      modsError = undefined
      clearStalePendingReplace()
      emitCounts()
    }
    notifyAllOffAutoExited()
    return true
  }

  async function handleAllOffAfterEnable(wasAllOff: boolean): Promise<boolean> {
    if (!wasAllOff || unmounted) return false
    if (modList && !modList.allOff) {
      notifyAllOffAutoExited()
      return false
    }
    return exitAllOffIfActive()
  }

  async function setBuiltinMenuEnabled(id: string, enabled: boolean): Promise<void> {
    if (isBusy() || unmounted) return
    const targetMenu = builtinMenus.find(m => m.id === id)
    const activeName = targetMenu?.displayName || id
    const wasAllOff = enabled && Boolean(modList?.allOff && !modList.envOff)
    setBusy(true)
    const reqBuiltin = ++builtinRequest
    try {
      const result = await invoke<BuiltinMenuSetResult>('builtin_menu_set_enabled', {
        config: getConfig(),
        id,
        enabled,
      })
      if (!unmounted && reqBuiltin === builtinRequest) {
        builtinMenus = result.menus
        builtinError = undefined
        if (result.conflictSwitched) {
          const peerMenu = result.menus.find(
            m => m.asiName.toLowerCase() === result.conflictSwitched!.toLowerCase(),
          )
          const peerName = peerMenu?.displayName || result.conflictSwitched
          notify(t('mods.conflictSwitched', { active: activeName, peer: peerName }))
        }
        for (const warning of result.warnings) {
          notify(warning, true)
        }
      }
      await refreshListOnly()
      await handleAllOffAfterEnable(wasAllOff)
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      await refresh(false)
    } else {
      render()
    }
  }

  async function change(command: string, args: Record<string, unknown>): Promise<boolean> {
    if (isBusy() || unmounted) return false
    setBusy(true)
    const request = ++modsRequest
    let changed = false
    try {
      const next = await invoke<ModList>(command, { config: getConfig(), ...args })
      changed = true
      if (!unmounted && request === modsRequest) {
        modList = next
        modsError = undefined
        clearStalePendingReplace()
        emitCounts()
      }
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if ((!changed || pendingRefresh) && !unmounted) {
      pendingRefresh = false
      await refresh(false)
    } else {
      render()
    }
    return changed
  }

  function notifyCatalogConflictSwitched(
    activeId: string,
    activeDisplayName: string,
    prevEnabledInGroup: CatalogModView[],
    nextCatalog: CatalogSnapshot,
  ): void {
    if (prevEnabledInGroup.length === 0) return
    const turnedOffNames = prevEnabledInGroup
      .filter(prev => {
        if (prev.id === activeId) return false
        const after = nextCatalog.mods.find(m => m.id === prev.id)
        return after && !after.enabled
      })
      .map(modDisplayName)
    if (turnedOffNames.length > 0) {
      notify(
        t('mods.conflictSwitched', {
          active: activeDisplayName,
          peer: turnedOffNames.join(getLang() === 'ar' ? '، ' : ', '),
        }),
      )
    }
  }

  async function installCatalogMod(id: string): Promise<void> {
    if (isBusy() || installingIds.has(id) || unmounted) return
    const existing = catalog?.mods.find(m => m.id === id)
    const wasUpdate = !!(existing?.installed && existing.updateAvailable)
    const wasAllOff = Boolean(modList?.allOff && !modList.envOff)
    const prevEnabledInGroup = existing?.exclusiveGroup
      ? (catalog?.mods ?? []).filter(
          m => m.id !== id && m.installed && m.enabled && m.exclusiveGroup === existing.exclusiveGroup,
        )
      : []
    installingIds.add(id)
    setBusy(true)
    progressById.set(id, { id, downloaded: 0, total: 0, phase: 'downloading' })
    updateProgressNodeOnly(id)
    const reqCatalog = ++catalogRequest
    try {
      const nextCatalog = await invoke<CatalogSnapshot>('mod_catalog_install', {
        config: getConfig(),
        id,
        enableAfter: true,
      })
      if (!unmounted && reqCatalog === catalogRequest) {
        catalog = nextCatalog
        catalogError = undefined
        const updatedMod = nextCatalog.mods.find(m => m.id === id)
        const displayName = updatedMod ? modDisplayName(updatedMod) : id
        notify(
          wasUpdate
            ? t('mods.catalog.updatedNotice', { name: displayName })
            : t('mods.catalog.installedNotice', { name: displayName }),
        )
        notifyCatalogConflictSwitched(id, displayName, prevEnabledInGroup, nextCatalog)
      }
      await refreshListOnly()
      await handleAllOffAfterEnable(wasAllOff)
    } catch (error) {
      notify(String(error), true)
    } finally {
      installingIds.delete(id)
      progressById.delete(id)
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      await refresh(false)
    } else {
      render()
    }
  }

  async function setCatalogModEnabled(id: string, enabled: boolean): Promise<void> {
    if (isBusy() || installingIds.has(id) || unmounted) return
    const targetMod = catalog?.mods.find(m => m.id === id)
    const wasAllOff = enabled && Boolean(modList?.allOff && !modList.envOff)
    const prevEnabledInGroup = enabled && targetMod?.exclusiveGroup
      ? (catalog?.mods ?? []).filter(
          m => m.id !== id && m.installed && m.enabled && m.exclusiveGroup === targetMod.exclusiveGroup,
        )
      : []
    setBusy(true)
    const reqCatalog = ++catalogRequest
    try {
      const nextCatalog = await invoke<CatalogSnapshot>('mod_catalog_set_enabled', {
        config: getConfig(),
        id,
        enabled,
      })
      if (!unmounted && reqCatalog === catalogRequest) {
        catalog = nextCatalog
        catalogError = undefined
        const updatedMod = nextCatalog.mods.find(m => m.id === id)
        const displayName = updatedMod ? modDisplayName(updatedMod) : id
        notifyCatalogConflictSwitched(id, displayName, prevEnabledInGroup, nextCatalog)
      }
      await refreshListOnly()
      await handleAllOffAfterEnable(wasAllOff)
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      await refresh(false)
    } else {
      render()
    }
  }

  async function removeCatalogMod(id: string): Promise<void> {
    if (isBusy() || installingIds.has(id) || unmounted) return
    const existing = catalog?.mods.find(m => m.id === id)
    const displayName = existing ? modDisplayName(existing) : id
    setBusy(true)
    const reqCatalog = ++catalogRequest
    try {
      const nextCatalog = await invoke<CatalogSnapshot>('mod_catalog_remove', {
        config: getConfig(),
        id,
      })
      if (!unmounted && reqCatalog === catalogRequest) {
        catalog = nextCatalog
        catalogError = undefined
        notify(t('mods.catalog.removedNotice', { name: displayName }))
      }
      await refreshListOnly()
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      await refresh(false)
    } else {
      render()
    }
  }

  async function addMod(source: string, overwrite: boolean): Promise<void> {
    pendingReplace = undefined
    if (isBusy() || unmounted) return
    const wasAllOff = Boolean(modList?.allOff && !modList.envOff)
    setBusy(true)
    const request = ++modsRequest
    try {
      const next = await invoke<ModList>('mods_add', { config: getConfig(), source, overwrite })
      if (!unmounted && request === modsRequest) {
        modList = next
        modsError = undefined
        emitCounts()
        notify(t('mods.addedNotice', { name: baseName(source) }))
        await handleAllOffAfterEnable(wasAllOff)
      }
    } catch (error) {
      const msg = String(error)
      if (!overwrite && /already installed/i.test(msg)) {
        pendingReplace = source
      } else {
        notify(msg, true)
      }
    } finally {
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      void refresh(false)
    } else {
      render()
    }
  }

  async function pickMod(): Promise<void> {
    if (pickingMod || isBusy() || unmounted) return
    pickingMod = true
    try {
      const chosen = await open({
        title: t('mods.dialogTitle'),
        directory: false,
        multiple: false,
        filters: [{ name: t('mods.dialogFilter'), extensions: ['dll', 'asi', 'zip'] }],
      })
      if (typeof chosen !== 'string' || unmounted) return
      const fileName = baseName(chosen)
      const lower = fileName.toLowerCase()
      if (modList?.mods.some(mod => mod.managedBy === null && mod.name.toLowerCase() === lower)) {
        pendingReplace = chosen
        render()
        return
      }
      await addMod(chosen, false)
    } finally {
      pickingMod = false
    }
  }

  async function onClick(event: MouseEvent): Promise<void> {
    const target = event.target as HTMLElement | null
    const button = target?.closest<HTMLButtonElement>('button')
    if (!button || !container.contains(button)) return

    try {
      if (button.dataset.catalogCat) {
        const nextCat = button.dataset.catalogCat as CatalogCategory
        if (nextCat !== activeCategory) {
          activeCategory = nextCat
          container.querySelectorAll<HTMLButtonElement>('[data-catalog-cat]').forEach(chip => {
            const active = chip.dataset.catalogCat === activeCategory
            chip.classList.toggle('is-active', active)
            chip.setAttribute('aria-pressed', active ? 'true' : 'false')
          })
          updateCatalogGridOnly()
        }
        return
      }
      if (button.dataset.catalogSource) {
        await invoke<void>('mod_catalog_open_source', { url: button.dataset.catalogSource })
        return
      }
      if (button.dataset.catalogInstall) {
        await installCatalogMod(button.dataset.catalogInstall)
        return
      }
      if (button.dataset.catalogRemove) {
        await removeCatalogMod(button.dataset.catalogRemove)
        return
      }
      const action = button.dataset.modsAction
      if (action) {
        switch (action) {
          case 'add':
            await pickMod()
            break
          case 'folder':
            try {
              await invoke<void>('mods_open_folder', { config: getConfig() })
            } catch (error) {
              notify(String(error), true)
            }
            break
          case 'refresh':
            await refresh(true)
            break
          case 'all-off':
            await change('mods_set_all_off', { off: true })
            break
          case 'replace-confirm':
            if (pendingReplace) await addMod(pendingReplace, true)
            break
          case 'replace-cancel':
            pendingReplace = undefined
            render()
            break
        }
        return
      }
      if (button.dataset.modMove && button.dataset.modPosition !== undefined) {
        const position = Number.parseInt(button.dataset.modPosition, 10)
        if (Number.isFinite(position) && position >= 1) {
          await change('mods_set_order', { name: button.dataset.modMove, position })
        }
        return
      }
      if (button.dataset.modRemove) {
        const name = button.dataset.modRemove
        if (await change('mods_remove', { name })) {
          notify(t('mods.removedNotice', { name }))
        }
      }
    } catch (error) {
      notify(String(error), true)
    }
  }

  async function onChange(event: Event): Promise<void> {
    const target = event.target as HTMLInputElement | null
    if (!target || !container.contains(target)) return
    if (!(target instanceof HTMLInputElement)) return
    if (target.dataset.modsCleanToggle) {
      await change('mods_set_all_off', { off: target.checked })
      return
    }
    if (target.dataset.builtinToggle) {
      await setBuiltinMenuEnabled(target.dataset.builtinToggle, target.checked)
      return
    }
    if (target.dataset.catalogToggle) {
      await setCatalogModEnabled(target.dataset.catalogToggle, target.checked)
      return
    }
    if (!target.dataset.modToggle) return
    const name = target.dataset.modToggle
    if (target.checked) {
      const wasAllOff = Boolean(modList?.allOff && !modList.envOff)
      const ok = await change('mods_enable', { name })
      if (ok && await handleAllOffAfterEnable(wasAllOff)) {
        render()
      }
    } else {
      await change('mods_disable', { name })
    }
  }

  function onInput(event: Event): void {
    const target = event.target as HTMLInputElement | null
    if (!target || target.dataset.catalogSearch !== '1' || !container.contains(target)) return
    searchQuery = target.value
    updateCatalogGridOnly()
  }

  const clickListener = (event: MouseEvent) => {
    void onClick(event)
  }
  const changeListener = (event: Event) => {
    void onChange(event)
  }
  const inputListener = (event: Event) => {
    onInput(event)
  }

  container.addEventListener('click', clickListener)
  container.addEventListener('change', changeListener)
  container.addEventListener('input', inputListener)

  void listen<CatalogProgressPayload>('mod-catalog-progress', event => {
    if (unmounted) return
    const payload = event.payload
    if (!payload?.id) return
    progressById.set(payload.id, payload)
    if (installingIds.has(payload.id)) {
      updateProgressNodeOnly(payload.id)
    }
  }).then(fn => {
    if (unmounted) {
      fn()
    } else {
      unlistenProgress = fn
    }
  }).catch(() => {
    // Event listener unavailable outside Tauri runtime.
  })

  if (initialHealthSession) {
    activeLaunchSessionId = initialHealthSession.id
    activeLaunchStartUnixMs = initialHealthSession.startUnixMs
    if (!initialHealthSession.exited) {
      healthPending = true
      healthChecked = false
    } else {
      healthPending = false
    }
  }

  render()
  void refresh(false).then(() => {
    if (!unmounted && initialHealthSession?.exited && activeLaunchSessionId === initialHealthSession.id) {
      void fetchHealthReport(initialHealthSession.id, initialHealthSession.startUnixMs)
    }
  })

  return {
    refresh: () => refresh(false),
    onPlayStart(launchSessionId: string, launchStartUnixMs: number) {
      if (unmounted) return
      activeLaunchSessionId = launchSessionId
      activeLaunchStartUnixMs = launchStartUnixMs
      healthPending = true
      healthChecked = false
      healthInFlightSessionId = undefined
      healthCompletedSessionId = undefined
      healthByModId.clear()
      healthRequest++
      updateHealthBadgesInPlace()
    },
    onGameExit() {
      if (unmounted || !activeLaunchSessionId) return
      if (healthInFlightSessionId === activeLaunchSessionId || healthCompletedSessionId === activeLaunchSessionId) return
      void fetchHealthReport(activeLaunchSessionId, activeLaunchStartUnixMs)
    },
    unmount() {
      unmounted = true
      clearToastHost()
      unlistenProgress?.()
      unlistenProgress = undefined
      container.removeEventListener('click', clickListener)
      container.removeEventListener('change', changeListener)
      container.removeEventListener('input', inputListener)
    },
  }
}
