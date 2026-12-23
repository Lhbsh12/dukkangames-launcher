import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getLang } from './i18n/index'

export interface SetupSelfUpdateInfo {
  currentVersion: string
  latestVersion: string
  updateAvailable: boolean
  releaseUrl: string
  downloadUrl?: string | null
  expectedSha256?: string | null
  verifiedSignature: boolean
}

interface SetupUpdateProgress {
  stage: string
  bytesDownloaded: number
  totalBytes: number
}

const POPOVER_ID = 'dukkan-update-popover'
const CURRENT_VERSION = '3.0.3'

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const ICON_UPDATE = `<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><polyline points="21 3 21 9 15 9"/></svg>`
const ICON_ARROW = `<svg class="vc-icon-flip-rtl" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 12h14M13 6l6 6-6 6"/></svg>`

let info: SetupSelfUpdateInfo | null = null
let checking = false
let installing = false
let errorMsg = ''
let progressPct: number | null = null
let progressText = ''
let autoChecked = false
let unlistenProgress: UnlistenFn | null = null
let cleanupFallbackDismiss: (() => void) | null = null

export function renderUpdateButtonHtml(id: string, compact = false): string {
  const isAr = getLang() === 'ar'
  const hasUpdate = Boolean(info?.updateAvailable)
  const label = hasUpdate && info?.latestVersion
    ? (compact ? `v${info.latestVersion}` : (isAr ? `تحديث v${info.latestVersion}` : `Update v${info.latestVersion}`))
    : (isAr ? 'تحديث' : 'Update')
  const title = hasUpdate && info?.latestVersion
    ? (isAr ? `يتوفر تحديث جديد v${info.latestVersion}` : `New launcher update v${info.latestVersion} available`)
    : (isAr ? 'فحص تحديثات المشغّل' : 'Check for launcher updates')
  return `<button type="button" class="vc-pill-btn vc-update-btn${hasUpdate ? ' has-update' : ''}" id="${esc(id)}" data-launcher-update-btn="1" title="${esc(title)}" aria-label="${esc(title)}">${ICON_UPDATE}<span class="vc-update-label">${esc(label)}</span>${hasUpdate ? '<span class="vc-update-dot" aria-hidden="true"></span>' : ''}</button>`
}

function syncAllUpdateButtons(): void {
  const isAr = getLang() === 'ar'
  const hasUpdate = Boolean(info?.updateAvailable)
  document.querySelectorAll<HTMLButtonElement>('[data-launcher-update-btn="1"]').forEach((btn) => {
    const compact = btn.id === 'qpUpdateBtn'
    btn.classList.toggle('has-update', hasUpdate)
    const title = hasUpdate && info?.latestVersion
      ? (isAr ? `يتوفر تحديث جديد v${info.latestVersion}` : `New launcher update v${info.latestVersion} available`)
      : checking
        ? (isAr ? 'جارٍ فحص التحديثات…' : 'Checking for updates…')
        : (isAr ? 'فحص تحديثات المشغّل' : 'Check for launcher updates')
    btn.title = title
    btn.setAttribute('aria-label', title)
    const labelEl = btn.querySelector<HTMLElement>('.vc-update-label')
    if (labelEl) {
      labelEl.textContent = hasUpdate && info?.latestVersion
        ? (compact ? `v${info.latestVersion}` : (isAr ? `تحديث v${info.latestVersion}` : `Update v${info.latestVersion}`))
        : (isAr ? 'تحديث' : 'Update')
    }
    let dot = btn.querySelector<HTMLElement>('.vc-update-dot')
    if (hasUpdate && !dot) {
      dot = document.createElement('span')
      dot.className = 'vc-update-dot'
      dot.setAttribute('aria-hidden', 'true')
      btn.appendChild(dot)
    } else if (!hasUpdate && dot) {
      dot.remove()
    }
  })
}

function ensurePopover(): HTMLElement {
  let pop = document.getElementById(POPOVER_ID)
  if (!pop) {
    pop = document.createElement('div')
    pop.id = POPOVER_ID
    pop.className = 'vc-update-popover'
    pop.setAttribute('popover', 'auto')
    document.body.appendChild(pop)
  }
  return pop
}

function renderPopover(): void {
  const pop = ensurePopover()
  const isAr = getLang() === 'ar'
  pop.dir = isAr ? 'rtl' : 'ltr'
  const current = info?.currentVersion || CURRENT_VERSION
  const latest = info?.latestVersion || current
  const hasUpdate = Boolean(info?.updateAvailable)
  const verified = Boolean(info?.verifiedSignature)
  const releaseUrl = info?.releaseUrl || 'https://github.com/Lhbsh12/dukkangames-launcher/releases/latest'

  let bodyHtml = ''
  if (checking) {
    bodyHtml = `<p class="vc-upd-desc">${esc(isAr ? 'جارٍ التحقق من وجود إصدار جديد للمشغّل…' : 'Checking for a newer launcher release…')}</p>`
  } else if (installing) {
    const pct = progressPct ?? 35
    bodyHtml = `
      <p class="vc-upd-desc" id="vcUpdProgressDesc">${esc(progressText || (isAr ? 'جارٍ التنزيل والتحقق وإعادة التشغيل…' : 'Downloading, verifying signature, and restarting…'))}</p>
      <div class="vc-progress-track"><div class="vc-progress-fill" id="vcUpdProgressFill" style="width:${pct}%"></div></div>
    `
  } else if (errorMsg) {
    bodyHtml = `<div class="vc-banner is-danger" dir="auto">${esc(errorMsg)}</div>`
  } else if (hasUpdate) {
    bodyHtml = `
      <div class="vc-upd-versions">
        <div><span>${esc(isAr ? 'المثبّت حالياً' : 'Installed')}</span><strong>${bdi(`v${current}`)}</strong></div>
        <span aria-hidden="true">${ICON_ARROW}</span>
        <div><span>${esc(isAr ? 'الإصدار الجديد' : 'Latest')}</span><strong>${bdi(`v${latest}`)}</strong></div>
      </div>
      <div class="vc-upd-badge-row">
        <span class="vc-badge ${verified ? 'vc-badge-ok' : 'vc-badge-warn'}">${esc(
          verified
            ? (isAr ? 'توقيع رقمي موثّق (Ed25519 + SHA-256)' : 'Signature Verified (Ed25519 + SHA-256)')
            : (isAr ? 'التوقيع غير متوفر — التحميل اليدوي فقط' : 'Signature missing — manual download only'),
        )}</span>
      </div>
      <div class="vc-banner is-ok" style="font-size:12px;">${esc(
        isAr
          ? 'ملفات اللعبة والتخزينات وإعدادات لوحة المفاتيح تبقى آمنة 100% عند التحديث.'
          : 'Your game files, saves, keybinds, and settings stay 100% untouched during update.',
      )}</div>
    `
  } else {
    bodyHtml = `
      <div class="vc-banner is-ok" style="font-size:12.5px;">${isAr
        ? `المشغّل محدّث لآخر إصدار (${bdi(`v${current}`)})!`
        : `Your launcher is up to date (${bdi(`v${current}`)})!`}</div>
    `
  }

  pop.innerHTML = `
    <div class="vc-upd-head">
      <strong>${esc(isAr ? 'تحديث مشغّل دكّان الألعاب' : 'DukkanGames Launcher Update')}</strong>
      <button type="button" class="vc-upd-close" id="vcUpdCloseBtn" aria-label="${esc(isAr ? 'إغلاق' : 'Close')}">✕</button>
    </div>
    ${bodyHtml}
    <div class="vc-upd-actions">
      ${
        hasUpdate && verified && !installing
          ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="vcUpdInstallBtn">${esc(isAr ? 'تحديث وإعادة التشغيل' : 'Install & Restart')}</button>`
          : ''
      }
      ${
        hasUpdate
          ? `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="vcUpdOpenPageBtn">${esc(isAr ? 'صفحة الإصدار' : 'Release Page')}</button>`
          : ''
      }
      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="vcUpdRecheckBtn" ${checking || installing ? 'disabled' : ''}>${esc(isAr ? 'إعادة الفحص' : 'Check Again')}</button>
    </div>
  `

  pop.querySelector('#vcUpdCloseBtn')?.addEventListener('click', () => {
    closePopover(pop)
  })
  pop.querySelector('#vcUpdRecheckBtn')?.addEventListener('click', () => {
    void checkLauncherUpdate(true)
  })
  pop.querySelector('#vcUpdOpenPageBtn')?.addEventListener('click', () => {
    void invoke('open_external_url', { url: releaseUrl }).catch((err) => {
      errorMsg = formatUpdateError(String(err))
      renderPopover()
    })
  })
  pop.querySelector('#vcUpdInstallBtn')?.addEventListener('click', () => {
    void installLauncherUpdate()
  })
}

function closePopover(pop: HTMLElement): void {
  if (cleanupFallbackDismiss) {
    cleanupFallbackDismiss()
    cleanupFallbackDismiss = null
  }
  pop.style.display = ''
  try { (pop as HTMLElement & { hidePopover?: () => void }).hidePopover?.() } catch {}
}

function formatUpdateError(raw: string): string {
  const isAr = getLang() === 'ar'
  if (/stop gta vi|game is running|engine is running/i.test(raw)) {
    return isAr
      ? 'أغلق لعبة GTA VI أولاً قبل تحديث المشغّل.'
      : 'Close GTA VI before updating the launcher.'
  }
  if (/download|shader|busy|active|in progress/i.test(raw)) {
    return isAr
      ? 'انتظر حتى تكتمل العملية الحالية (تحميل أو تجهيز المظللات أو فحص الملفات) ثم أعد المحاولة.'
      : 'Wait for the current task (download, shader prep, or file check) to finish before updating.'
  }
  if (/403|rate limit/i.test(raw)) {
    return isAr
      ? 'خادم التحديثات مزدحم حالياً. حاول بعد دقيقة أو افتح صفحة الإصدار.'
      : 'Update server is temporarily rate-limited. Try again shortly.'
  }
  if (/error sending request|dns|connect|timed out|offline/i.test(raw)) {
    return isAr
      ? 'تعذر الاتصال بخادم التحديثات. تأكد من اتصالك بالإنترنت ثم أعد المحاولة.'
      : 'Could not reach the update server. Check your internet connection and try again.'
  }
  return raw
}

export async function checkLauncherUpdate(fromUser = false): Promise<SetupSelfUpdateInfo | null> {
  if (checking || installing) return info
  checking = true
  if (fromUser) errorMsg = ''
  syncAllUpdateButtons()
  if (fromUser) renderPopover()
  try {
    const res = await invoke<SetupSelfUpdateInfo>('check_setup_update')
    if (res && typeof res.currentVersion === 'string') {
      info = res
    }
    errorMsg = ''
  } catch (err) {
    if (fromUser) {
      errorMsg = formatUpdateError(String(err))
    }
  } finally {
    checking = false
    syncAllUpdateButtons()
    const pop = document.getElementById(POPOVER_ID)
    if (fromUser || (pop && pop.matches(':popover-open'))) {
      renderPopover()
    }
  }
  return info
}

async function installLauncherUpdate(): Promise<void> {
  if (installing || !info?.updateAvailable || !info.verifiedSignature) return
  installing = true
  errorMsg = ''
  progressPct = 10
  progressText = getLang() === 'ar' ? 'جارٍ تنزيل التحديث الموثّق…' : 'Downloading verified update…'
  renderPopover()
  try {
    if (!unlistenProgress) {
      unlistenProgress = await listen<SetupUpdateProgress>('setup-update-progress', (ev) => {
        const p = ev.payload
        if (!p) return
        progressPct = p.totalBytes > 0 ? Math.min(98, Math.round((p.bytesDownloaded / p.totalBytes) * 100)) : null
        progressText = getLang() === 'ar'
          ? `جارٍ تنزيل التحديث (${progressPct ?? 0}%)…`
          : `Downloading update (${progressPct ?? 0}%)…`
        if (installing) {
          const desc = document.getElementById('vcUpdProgressDesc')
          if (desc) desc.textContent = progressText
          const fill = document.getElementById('vcUpdProgressFill')
          if (fill && progressPct !== null) fill.style.width = `${progressPct}%`
        }
      }).catch(() => null)
    }
    const didUpdate = await invoke<boolean>('install_setup_update')
    if (!didUpdate) {
      installing = false
      progressPct = null
      progressText = ''
      if (info) info = { ...info, updateAvailable: false }
      syncAllUpdateButtons()
      renderPopover()
    }
  } catch (err) {
    installing = false
    progressPct = null
    progressText = ''
    errorMsg = formatUpdateError(String(err))
    renderPopover()
  } finally {
    if (unlistenProgress) {
      unlistenProgress()
      unlistenProgress = null
    }
  }
}

export function openLauncherUpdatePopover(): void {
  const pop = ensurePopover()
  renderPopover()
  try {
    const api = pop as HTMLElement & { showPopover?: () => void }
    if (!pop.matches(':popover-open')) {
      api.showPopover?.()
    }
  } catch {
    pop.style.display = 'flex'
    if (cleanupFallbackDismiss) cleanupFallbackDismiss()
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') closePopover(pop)
    }
    const onPointerDown = (e: PointerEvent) => {
      if (!pop.contains(e.target as Node)) closePopover(pop)
    }
    document.addEventListener('keydown', onKey)
    const timer = window.setTimeout(() => {
      document.addEventListener('pointerdown', onPointerDown)
    }, 0)
    cleanupFallbackDismiss = () => {
      window.clearTimeout(timer)
      document.removeEventListener('keydown', onKey)
      document.removeEventListener('pointerdown', onPointerDown)
    }
  }
  if (!info && !checking) {
    void checkLauncherUpdate(true)
  }
}

export function bindUpdateButtons(root: ParentNode): void {
  root.querySelectorAll<HTMLButtonElement>('[data-launcher-update-btn="1"]').forEach((btn) => {
    btn.addEventListener('click', () => {
      openLauncherUpdatePopover()
    })
  })
  syncAllUpdateButtons()
  const openPop = document.getElementById(POPOVER_ID)
  if (openPop && (openPop.matches(':popover-open') || openPop.style.display === 'flex')) {
    renderPopover()
  }
  if (!autoChecked) {
    autoChecked = true
    window.setTimeout(() => {
      void checkLauncherUpdate(false)
    }, 600)
  }
}
