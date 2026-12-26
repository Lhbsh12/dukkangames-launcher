import { invoke } from '@tauri-apps/api/core'
import { icons } from './controls'
import { getLang, tHtml, tText } from './i18n/index'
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

function esc(value: unknown): string {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]!)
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
  let modsError: string | undefined
  let busy = false
  let pendingRefresh = false
  let modsRequest = 0
  let builtinRequest = 0
  let healthRequest = 0
  let unmounted = false
  let activeLaunchSessionId: string | undefined
  let activeLaunchStartUnixMs: number | undefined
  let healthPending = false
  let healthChecked = false
  let healthInFlightSessionId: string | undefined
  let healthCompletedSessionId: string | undefined
  const healthByModId = new Map<string, ModHealthEntry>()
  let preflightIssues: ModHealthIssue[] = []
  let preflightRequest = 0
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
        '[data-builtin-toggle], [data-mods-clean-toggle], [data-mods-action="all-off"]',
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
        return tText('mods.healthOk')
      case 'degraded':
        return tText('mods.healthDegraded')
      case 'failed':
        return tText('mods.healthFailed')
      case 'pending':
      default:
        return tText('mods.healthPending')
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
          `<li class="mods-health-issue is-${esc(issue.severity || 'degraded')}"><span class="mods-health-source"><bdi dir="ltr" class="ltr-isolate">${esc(issue.source)}</bdi></span><code class="mods-health-line ltr-isolate" dir="ltr">${esc(issue.line)}</code></li>`,
      )
      .join('')
    return `
      <div class="mods-health-wrap" data-health-mod="${esc(id)}">
        ${badge}
        <details class="mods-health-details">
          <summary>${esc(tText('mods.healthDetailsToggle'))} (${issues.length})</summary>
          <ul class="mods-health-issues">${items}</ul>
        </details>
      </div>`
  }

  function describePreflightIssue(issue: ModHealthIssue, isAr: boolean): string {
    const src = (issue.source || '').toLowerCase()
    const line = (issue.line || '').toLowerCase()
    if (src.includes('vise.ini') || line.includes('vise.ini')) {
      return isAr
        ? 'ملف إعدادات القائمة مفقود أو يحتاج إلى مراجعة.'
        : 'Menu configuration file is missing or needs attention.'
    }
    if (
      src.includes('vise-bundle') ||
      src.includes('vise_core') ||
      line.includes('vise_core') ||
      line.includes('host')
    ) {
      return isAr
        ? 'ملف دعم أساسي للقائمة مفقود أو غير متطابق.'
        : 'A required menu support file is missing or mismatched.'
    }
    if (
      src.includes('manifest') ||
      src.includes('builtin-menus') ||
      line.includes('preset file') ||
      line.includes('size mismatch') ||
      line.includes('sha-256')
    ) {
      return isAr
        ? 'ملفات القوائم المدمجة غير مكتملة أو غير محدّثة.'
        : 'Built-in menu files are incomplete or out of date.'
    }
    if (line.includes('flat') || line.includes('layout') || line.includes('plugins')) {
      return isAr
        ? 'بعض ملفات المودات موجودة في مجلد غير صحيح.'
        : 'Some mod files are placed in the wrong folder.'
    }
    if (line.includes('require') || line.includes('luau')) {
      return isAr
        ? 'أحد سكربتات المودات يفتقد ملفاً مطلوباً.'
        : 'A mod script is missing a required file.'
    }
    if (issue.severity === 'failed') {
      return isAr
        ? 'تم اكتشاف مشكلة في إعداد المودات. جرّب التحديث أو إعادة تفعيل القائمة.'
        : 'A mod setup issue was detected. Try refreshing or re-enabling the menu.'
    }
    return isAr
      ? 'تم اكتشاف تنبيه بسيط في إعدادات المودات.'
      : 'A minor mod configuration warning was detected.'
  }

  function renderPreflightMarkup(): string {
    if (preflightIssues.length === 0) return ''
    const isAr = getLang() === 'ar'
    const hasFailed = preflightIssues.some(i => i.severity === 'failed')
    const title = hasFailed
      ? (isAr ? 'فحص إعداد المودات اكتشف مشكلة' : 'Mod setup check found an issue')
      : (isAr ? 'تنبيه من فحص إعداد المودات' : 'Mod setup check notice')
    const uniqueMessages = Array.from(
      new Set(preflightIssues.map(issue => describePreflightIssue(issue, isAr))),
    )
    return renderCallout('warn', esc(title), esc(uniqueMessages.join(' ')))
  }

  function updatePreflightCalloutInPlace(): void {
    const slot = container.querySelector<HTMLElement>('[data-preflight-slot]')
    if (slot) slot.innerHTML = renderPreflightMarkup()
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

  function emitCounts(): void {
    if (!modList) return
    const builtinInstalled = builtinMenus.filter(m => m.installed || m.enabled)
    const builtinEnabled = builtinInstalled.filter(m => m.enabled).length
    onCountChange?.(builtinEnabled, builtinInstalled.length, modList.allOff || modList.envOff)
  }

  function menuDescription(menu: BuiltinMenuStatus): string {
    const isAr = getLang() === 'ar'
    if (!menu.available) {
      return isAr ? 'غير متوفرة في هذا الإصدار.' : 'Not available in this build.'
    }
    if (menu.id === 'mango-menu') {
      return isAr
        ? 'قائمة خفيفة وسريعة مدمجة محلياً لاستدعاء المركبات وتخصيص اللعب.'
        : 'Lightweight offline menu for vehicles, teleports, and quick gameplay controls.'
    }
    if (menu.id === 'vise-menu') {
      return isAr
        ? 'قائمة شاملة مدمجة محلياً مع تحكم كامل بعناصر اللعبة وواجهة عربية.'
        : 'Full-featured offline menu with world controls, spawning, and Arabic interface support.'
    }
    return isAr
      ? 'قائمة مدمجة اختيارية — معطّلة افتراضياً.'
      : 'Optional built-in menu — off by default.'
  }

  function resolvedMenuHotkey(menu: BuiltinMenuStatus): string {
    if (menu.id === 'mango-menu') {
      return menu.hotkey && menu.hotkey.includes('LB+RB')
        ? menu.hotkey
        : 'F4 / L1+R1+↓ (LB+RB+↓)'
    }
    if (menu.id === 'vise-menu') {
      return menu.hotkey && !menu.hotkey.includes('L1+R1')
        ? menu.hotkey
        : 'F4 / R1+← (RB+←)'
    }
    return menu.hotkey
  }

  function menuControlHintHtml(menu: BuiltinMenuStatus): string {
    if (!menu.available) return ''
    if (menu.id === 'mango-menu') {
      return `<p class="mods-meta" data-menu-hint="mango-menu">${tHtml('mods.mangoMenuHint')}</p>`
    }
    if (menu.id === 'vise-menu') {
      return `<p class="mods-meta" data-menu-hint="vise-menu">${tHtml('mods.viseMenuHint')}</p>`
    }
    return ''
  }

  function renderBuiltinCard(
    menu: BuiltinMenuStatus,
    locked: boolean,
    envOff: boolean,
    allOff: boolean,
  ): string {
    const isAr = getLang() === 'ar'
    const safeId = esc(menu.id)
    const displayName = menu.displayName || menu.id
    const cardLocked = locked || !menu.available
    const lockAttr = cardLocked ? 'disabled' : ''
    const lockTitle = isBusy() ? ` title="${esc(tText('mods.busyLockNote'))}"` : ''
    const pausedByClean = menu.enabled && (allOff || envOff)
    const dotClass = !menu.enabled ? 'hollow' : pausedByClean ? 'warn' : 'ok'
    const hotkeyText = resolvedMenuHotkey(menu)
    const hotkeyBadge = hotkeyText
      ? `<span class="mods-hotkey-badge">${tHtml('mods.builtinHotkeyBadge', { key: hotkeyText })}</span>`
      : ''
    const oneActiveBadge = menu.conflictGroup
      ? `<span class="mods-excl-badge${menu.enabled && !pausedByClean ? ' is-active' : ' is-peer'}">${esc(tText('mods.oneMenuActiveBadge'))}</span>`
      : ''
    const arabicBadge = menu.arabicStatus === 'ready'
      ? `<span class="mods-badge-ar">${esc(isAr ? 'عربي' : 'AR Ready')}</span>`
      : ''
    const pausedNote = pausedByClean
      ? `<p class="mods-paused-note">${esc(isAr ? 'متوقفة مؤقتاً أثناء وضع الأداء النظيف.' : 'Paused while Clean Performance Mode is on.')}</p>`
      : ''

    return `
      <article class="mods-builtin-card${menu.enabled ? ' is-enabled' : ''}${pausedByClean ? ' is-paused' : ''}${!menu.available ? ' is-unavailable' : ''}" data-builtin-card="${safeId}">
        <div class="mods-card-head">
          <div class="mods-card-title-group">
            <div class="mods-title-line">
              <span class="dot ${dotClass}"></span>
              <h3 class="mods-name" dir="auto">${esc(displayName)}</h3>
            </div>
            <div class="mods-catalog-badges">
              <span class="mods-local-badge">${esc(tText('mods.builtinLocalBadge'))}</span>
              ${arabicBadge}
              ${oneActiveBadge}
              ${hotkeyBadge}
            </div>
          </div>
          <label class="switch"${lockTitle}>
            <input type="checkbox" data-builtin-toggle="${safeId}" aria-label="${esc(tText('mods.enableAria', { name: displayName }))}" ${menu.enabled ? 'checked' : ''} ${lockAttr}>
            <span class="switch-track"></span>
          </label>
        </div>
        <p class="mods-detail">${esc(menuDescription(menu))}</p>
        ${menuControlHintHtml(menu)}
        ${pausedNote}
        <div data-health-slot="${esc(menu.id)}" data-health-active="${menu.enabled && !pausedByClean ? '1' : '0'}">${renderHealthMarkup(menu.id, menu.enabled && !pausedByClean)}</div>
      </article>`
  }

  function renderCallout(
    variant: 'neutral' | 'warn' | 'info',
    title: string,
    body: string,
  ): string {
    const cls = variant === 'neutral' ? 'callout mods-callout' : `callout mods-callout is-${variant}`
    return `
      <div class="${cls}" role="note">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <p class="callout-text"><strong>${title}</strong> ${body}</p>
        </div>
      </div>`
  }

  function render(): void {
    if (unmounted) return
    const scroller = container.closest<HTMLElement>('.workspace-scroll')
    const savedScrollTop = scroller ? scroller.scrollTop : 0

    const list = modList
    const locked = isBusy() || !list || !!list.gameFolder
    const builtinInstalled = builtinMenus.filter(m => m.installed || m.enabled)
    const builtinEnabled = builtinInstalled.filter(m => m.enabled).length
    const off = !!list && (list.allOff || list.envOff)
    const isAr = getLang() === 'ar'

    let summary = modsError ? tText('mods.summaryUnavailable') : tText('mods.summaryReading')
    if (list) {
      if (list.envOff || list.allOff) {
        summary = isAr
          ? 'وضع الأداء النظيف — القوائم متوقفة'
          : 'Clean Performance — menus off'
      } else if (builtinEnabled > 0) {
        summary = isAr
          ? `قائمة واحدة نشطة (${builtinEnabled})`
          : `Menu Active (${builtinEnabled})`
      } else {
        summary = tText('mods.summaryEmpty')
      }
    }

    const builtinErrorHtml = builtinError
      ? renderCallout('warn', esc(tText('mods.builtinTitle')), esc(builtinError))
      : ''

    const builtinTitle = tText('mods.builtinTitle')
    const builtinSubHtml = tHtml('mods.builtinSub')
    const noteText = isAr
      ? 'تعمل قائمة واحدة فقط في كل مرة — تفعيل إحداهما يوقف الأخرى تلقائياً. التعريب العربي (كامل أو ترجمة فقط) يبقى منفصلاً في صفحة اللعب والتشغيل السريع ويعمل حتى مع وضع الأداء النظيف.'
      : 'Only one menu runs at a time — turning one on automatically turns the other off. Built-in Arabic (Full or Subtitles) stays separate on Play and Quick Play and keeps working in Clean Performance Mode.'

    const builtinCardsHtml = builtinMenus.length > 0
      ? `<div class="mods-builtin-grid">${builtinMenus.map(menu => renderBuiltinCard(menu, locked, !!list?.envOff, !!list?.allOff)).join('')}</div>`
      : `<section class="mods-list-card" aria-label="${esc(builtinTitle)}"><div class="mods-empty-state">${esc(modsError ?? (list ? tText('mods.emptyState') : tText('mods.summaryReading')))}</div></section>`

    const body = `
      <section class="mods-section" aria-label="${esc(builtinTitle)}">
        <div class="mods-section-head">
          <h2 class="mods-section-title">${esc(builtinTitle)}</h2>
          <p class="mods-section-sub">${builtinSubHtml}</p>
        </div>
        ${builtinErrorHtml}
        ${builtinCardsHtml}
        <div class="mods-note-strip" role="note">
          <span class="callout-icon">${icons.info}</span>
          <div>
            <div>${esc(noteText)}</div>
            <div style="margin-top:4px;">${tHtml('mods.engineOverlayHint')}</div>
          </div>
        </div>
      </section>`

    const allOffBtnDisabled = locked || !!list?.allOff || !!list?.envOff

    container.innerHTML = `
      <div class="mods-stack${isBusy() ? ' is-busy' : ''}" dir="${isAr ? 'rtl' : 'ltr'}">
        <section class="mods-header-bar">
          <div class="mods-summary">
            <div class="mods-summary-top">
              <span class="card-title">${esc(isAr ? 'المودات' : 'Mods')}</span>
              <span class="readiness-pill"><span class="dot ${list && !off ? 'ok' : 'warn'}"></span><span>${esc(summary)}</span></span>
            </div>
            ${list ? `<div class="mods-dir"><span class="mods-dir-text" title="${esc(list.dir)}"><bdi dir="ltr" class="ltr-isolate">${esc(list.dir)}</bdi></span></div>` : ''}
          </div>
          <div class="mods-top-actions">
            <label class="mods-clean-toggle-wrap" title="${esc(isAr ? 'عند التفعيل تتوقف جميع القوائم لتبقى اللعبة بأقصى سلاسة.' : 'When ON, no menus run — best baseline performance.')}">
              <span>${esc(isAr ? 'وضع الأداء النظيف' : 'Clean Performance')}</span>
              <span class="switch">
                <input type="checkbox" data-mods-clean-toggle="1" ${list?.allOff ? 'checked' : ''} ${locked ? 'disabled' : ''}>
                <span class="switch-track"></span>
              </span>
            </label>
            <button type="button" class="btn sm ghost" data-mods-action="all-off" ${allOffBtnDisabled ? 'disabled' : ''}>${esc(isAr ? 'إيقاف الكل' : 'Turn Off All')}</button>
            <button type="button" class="btn sm" data-mods-action="folder" title="${esc(isAr ? 'فتح مجلد المودات' : 'Open mods folder')}" ${list ? '' : 'disabled'}>${icons.folder}<span>${esc(isAr ? 'فتح مجلد المودات' : 'Open Mods Folder')}</span></button>
            <button type="button" class="btn sm" data-mods-action="refresh" ${isBusy() ? `disabled title="${esc(tText('mods.busyLockNote'))}"` : ''}>${icons.refresh}<span>${esc(tText('mods.refreshBtn'))}</span></button>
          </div>
        </section>
        ${list?.envOff ? renderCallout('warn', esc(tText('mods.envOffTitle')), esc(tText('mods.envOffBody'))) : ''}
        ${list && list.allOff && !list.envOff ? renderCallout('info', esc(tText('mods.allOffTitle')), esc(tText('mods.allOffBody'))) : ''}
        ${list?.gameFolder ? renderCallout('warn', esc(tText('mods.readOnlyTitle')), esc(tText('mods.readOnlyBody'))) : ''}
        <div data-preflight-slot>${renderPreflightMarkup()}</div>
        ${body}
      </div>`

    if (scroller) {
      scroller.scrollTop = savedScrollTop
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
      preflightIssues = Array.isArray(report.preflightIssues) ? report.preflightIssues : []
      healthByModId.clear()
      for (const entry of report.mods) {
        healthByModId.set(entry.id.toLowerCase(), entry)
      }
      updatePreflightCalloutInPlace()
      updateHealthBadgesInPlace()
    } catch (error) {
      if (healthInFlightSessionId === sessionId) healthInFlightSessionId = undefined
      if (unmounted || reqId !== healthRequest) return
      healthPending = false
      notify(String(error), true)
      updateHealthBadgesInPlace()
    }
  }

  async function fetchPreflightHealth(config: Config): Promise<void> {
    const reqId = ++preflightRequest
    try {
      const report = await invoke<HealthReport>('mod_catalog_health', {
        config,
        launchSessionId: activeLaunchSessionId ?? 'preflight',
        launchStartUnixMs: activeLaunchStartUnixMs ?? null,
      })
      if (unmounted || reqId !== preflightRequest) return
      preflightIssues = Array.isArray(report.preflightIssues) ? report.preflightIssues : []
      updatePreflightCalloutInPlace()
    } catch {
      if (unmounted || reqId !== preflightRequest) return
    }
  }

  async function refresh(): Promise<void> {
    if (isBusy()) {
      pendingRefresh = true
      return
    }
    const reqList = ++modsRequest
    const reqBuiltin = ++builtinRequest
    const reqPreflight = ++preflightRequest
    try {
      const config = getConfig()
      const [nextList, nextBuiltin, nextPreflight] = await Promise.all([
        fetchModList(config),
        invoke<BuiltinMenuStatus[]>('builtin_menus_list', { config }).catch(error => {
          builtinError = String(error)
          return undefined
        }),
        invoke<HealthReport>('mod_catalog_health', {
          config,
          launchSessionId: activeLaunchSessionId ?? 'preflight',
          launchStartUnixMs: activeLaunchStartUnixMs ?? null,
        }).catch(() => undefined),
      ])
      if (unmounted) return
      if (reqList === modsRequest) {
        modList = nextList
        modsError = undefined
      }
      if (reqBuiltin === builtinRequest && nextBuiltin) {
        builtinMenus = nextBuiltin
        builtinError = undefined
      }
      if (reqPreflight === preflightRequest && nextPreflight) {
        preflightIssues = Array.isArray(nextPreflight.preflightIssues)
          ? nextPreflight.preflightIssues
          : []
      }
      emitCounts()
    } catch (error) {
      if (unmounted || reqList !== modsRequest) return
      modList = undefined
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
        ? 'تم إيقاف وضع الأداء النظيف تلقائياً لتفعيل القائمة.'
        : 'Clean Performance Mode turned off automatically so your menu can load.',
    )
  }

  async function setAllOff(off: boolean): Promise<boolean> {
    if (isBusy() || unmounted) return false
    setBusy(true)
    const request = ++modsRequest
    let changed = false
    try {
      const next = await invoke<ModList>('mods_set_all_off', { config: getConfig(), off })
      changed = true
      if (!unmounted && request === modsRequest) {
        modList = next
        modsError = undefined
        emitCounts()
      }
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if ((!changed || pendingRefresh) && !unmounted) {
      pendingRefresh = false
      await refresh()
    } else {
      render()
    }
    return changed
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
          notify(tText('mods.conflictSwitched', { active: activeName, peer: peerName }))
        }
        for (const warning of result.warnings) {
          notify(warning, true)
        }
      }
      await refreshListOnly()
      if (wasAllOff && !unmounted && modList && !modList.allOff) {
        notifyAllOffAutoExited()
      }
    } catch (error) {
      notify(String(error), true)
    } finally {
      setBusy(false)
    }
    if (pendingRefresh && !unmounted) {
      pendingRefresh = false
      await refresh()
    } else {
      render()
      void fetchPreflightHealth(getConfig())
    }
  }

  async function onClick(event: MouseEvent): Promise<void> {
    const target = event.target as HTMLElement | null
    const button = target?.closest<HTMLButtonElement>('button')
    if (!button || !container.contains(button)) return

    try {
      switch (button.dataset.modsAction) {
        case 'folder':
          try {
            await invoke<void>('mods_open_folder', { config: getConfig() })
          } catch (error) {
            notify(String(error), true)
          }
          break
        case 'refresh':
          await refresh()
          break
        case 'all-off':
          await setAllOff(true)
          break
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
      await setAllOff(target.checked)
      return
    }
    if (target.dataset.builtinToggle) {
      await setBuiltinMenuEnabled(target.dataset.builtinToggle, target.checked)
    }
  }

  const clickListener = (event: MouseEvent) => {
    void onClick(event)
  }
  const changeListener = (event: Event) => {
    void onChange(event)
  }

  container.addEventListener('click', clickListener)
  container.addEventListener('change', changeListener)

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
  void refresh().then(() => {
    if (!unmounted && initialHealthSession?.exited && activeLaunchSessionId === initialHealthSession.id) {
      void fetchHealthReport(initialHealthSession.id, initialHealthSession.startUnixMs)
    }
  })

  return {
    refresh: () => refresh(),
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
      container.removeEventListener('click', clickListener)
      container.removeEventListener('change', changeListener)
    },
  }
}
