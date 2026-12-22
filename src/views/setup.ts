import { invoke } from '@tauri-apps/api/core'
import { getLang, t } from '../i18n/index'
import type { ActivationStatus, PortActivationResult } from '../types'

const bdi = (v: string) => `<bdi dir="ltr" class="ltr-isolate">${v}</bdi>`
const esc = (v: string) =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const FALLBACK_ACTIVATION: ActivationStatus = {
  valid: false,
  reason: 'checking',
  codePrefix: '',
  activatedAt: null,
  receiptPath: '%LOCALAPPDATA%\\DukkanGames\\receipt.json',
}

async function safeActivationStatus(): Promise<ActivationStatus> {
  try {
    const res = await invoke<ActivationStatus>('activation_status')
    if (res && typeof res.valid === 'boolean') return res
  } catch {
    // Offline or mock webview fallback.
  }
  return FALLBACK_ACTIVATION
}

export function mountSetupView(container: HTMLElement, _ctx?: { config?: unknown }): void {
  const isAr = getLang() === 'ar'
  const title = t('setup.title')
  let activation = FALLBACK_ACTIVATION
  let statusMsg = ''

  const render = () => {
    const badgeCls = activation.valid ? 'status-pill is-ok' : 'status-pill is-warn'
    const badgeText = activation.valid
      ? isAr ? 'إيصال صالح · بدون إعادة إدخال' : 'Valid Receipt · Zero Re-Prompt'
      : isAr ? 'يتطلب رمز التفعيل' : 'Activation Required'
    const offlineNote = isAr
      ? `صالح دون اتصال عبر الإيصال المحفوظ (${bdi(esc(activation.receiptPath))}).`
      : `Valid offline via saved receipt (${bdi(esc(activation.receiptPath))}).`

    container.innerHTML = `
      <section class="card" dir="${isAr ? 'rtl' : 'ltr'}">
        <div class="card-head">
          <h2 class="card-title">${esc(title)}</h2>
          <span class="${badgeCls}">${esc(badgeText)}</span>
        </div>
        <p class="card-desc">${offlineNote}</p>
        <div class="setup-grid">
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'متطلب القرص' : 'Disk Requirement'}</span>
            <span class="diag-v">${bdi('250+ GB')} ${isAr ? 'داخلي NVMe SSD (NTFS)' : 'free internal NVMe SSD (NTFS)'}</span>
          </div>
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'محمّل Cohort D' : 'Cohort D Downloader'}</span>
            <span class="diag-v">${bdi('download-state.json')} ${bdi('v2')} · ${bdi('12/24 GiB')}</span>
          </div>
        </div>
        <p class="card-meta">
          ${
            isAr
              ? `تنبيه الاستئناف: تحقق من سلامة أجزاء ${bdi('12/24 GiB')} قبل المتابعة. استخدم زر اختيار المجلد لتحديد مسار ${bdi('NTFS')} يدوياً.`
              : `Resume warning: verify ${bdi('12/24 GiB')} chunks before resuming. Use folder picker to select an ${bdi('NTFS')} target manually.`
          }
        </p>
        <div class="form-row">
          <input id="setupCodeInput" type="text" placeholder="${isAr ? 'أدخل رمز DKN (احتياطي)' : 'Fallback DKN code'}" />
          <button type="button" class="btn btn-sm" id="btnActivateCode">${isAr ? 'تفعيل الرمز' : 'Activate Code'}</button>
          <button type="button" class="btn btn-primary btn-sm" id="btnVerifyRepair">${isAr ? 'التحقق والإصلاح' : 'Verify & Repair'}</button>
        </div>
        <p class="card-meta" id="setupStatusMsg">${esc(statusMsg)}</p>
      </section>
    `

    container.querySelector('#btnActivateCode')?.addEventListener('click', async () => {
      const input = container.querySelector<HTMLInputElement>('#setupCodeInput')
      const code = input?.value.trim() ?? ''
      if (!code) return
      try {
        const res = await invoke<PortActivationResult>('activate_code', { code })
        if (res?.activation) activation = res.activation
        statusMsg = isAr ? res.messageAr || res.messageEn : res.messageEn
      } catch (err) {
        statusMsg = String(err)
      }
      render()
    })

    container.querySelector('#btnVerifyRepair')?.addEventListener('click', async () => {
      const cfg = _ctx?.config as { paths?: { gameDir?: string } } | undefined
      const targetDir = cfg?.paths?.gameDir?.trim() ?? ''
      if (!targetDir) {
        statusMsg = isAr ? 'حدد مجلد اللعبة أولاً قبل التحقق والإصلاح.' : 'Select your game folder first before verifying.'
        const msgEl = container.querySelector('#setupStatusMsg')
        if (msgEl) msgEl.textContent = statusMsg
        return
      }
      try {
        await invoke('verify_or_repair_data', {
          manifestUrl: 'https://cdn.dukkangames.com/data/data-manifest.json',
          targetDir,
          refetchMissing: true,
        })
        statusMsg = isAr ? 'اكتمل التحقق والإصلاح.' : 'Verification and repair completed.'
      } catch (err) {
        statusMsg = isAr ? `تعذر التحقق: ${String(err)}` : `Verification failed: ${String(err)}`
      }
      const msgEl = container.querySelector('#setupStatusMsg')
      if (msgEl) msgEl.textContent = statusMsg
    })
  }

  render()
  void safeActivationStatus().then((next) => {
    activation = next
    render()
  })
}
