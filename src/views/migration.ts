import { invoke } from '@tauri-apps/api/core'
import { getLang } from '../i18n/index'
import type { MigrationStatus } from '../types'

const bdi = (v: string) => `<bdi dir="ltr" class="ltr-isolate">${v}</bdi>`
const esc = (v: string) =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const DISMISS_KEY = 'dukkan.migrationBanner.dismissed'

const FALLBACK_MIGRATION: MigrationStatus = {
  detected: false,
  sourceVersion: null,
  sourceDir: null,
  targetDir: '%LOCALAPPDATA%\\DukkanGames\\Port',
  migrated: false,
  itemsMigrated: [],
  warnings: [],
}

async function safeMigrationStatus(): Promise<MigrationStatus> {
  try {
    const res = await invoke<MigrationStatus>('migration_status')
    if (res && typeof res.targetDir === 'string') return res
  } catch {
    // Offline or browser preview fallback.
  }
  return FALLBACK_MIGRATION
}

export function mountMigrationView(
  container: HTMLElement,
  opts?: { config?: unknown; initialStatus?: MigrationStatus | null },
): () => void {
  let disposed = false
  let dismissed = false
  try {
    dismissed = sessionStorage.getItem(DISMISS_KEY) === '1'
  } catch {
    dismissed = false
  }
  let status: MigrationStatus = opts?.initialStatus ?? FALLBACK_MIGRATION

  const render = () => {
    if (disposed) return
    if (dismissed || !status.detected) {
      container.innerHTML = ''
      return
    }
    const isAr = getLang() === 'ar'
    const importedPrefs = status.itemsMigrated.includes('bridge-prefs.json')
    const items = status.itemsMigrated.length
      ? status.itemsMigrated.map((i) => bdi(esc(i))).join(', ')
      : isAr
        ? 'تم التحقق من سلامة الملفات'
        : 'All existing files verified'
    const srcLabel = status.sourceVersion ? bdi(esc(status.sourceVersion)) : isAr ? 'الإصدار السابق' : 'Previous Port'

    container.innerHTML = `
      <section class="vc-card" dir="${isAr ? 'rtl' : 'ltr'}" style="display:flex;flex-direction:column;gap:6px;padding:9px 12px;border-color:rgba(16,185,129,0.4);">
        <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
          <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
            <span class="vc-badge vc-badge-ok">${status.migrated ? (isAr ? 'تم الترحيل بأمان' : 'Migrated Safely') : (isAr ? 'محمي وجاهز' : 'Safe & Ready')}</span>
            <strong style="font-size:0.86rem;">${isAr ? `تم نقل بياناتك من ${srcLabel}` : `Upgraded from ${srcLabel}`}</strong>
          </div>
          <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="migDismissBtn" style="padding:2px 8px;font-size:11px;">${isAr ? 'إخفاء' : 'Dismiss'}</button>
        </div>
        <div style="font-size:0.78rem;color:#cbd5e1;line-height:1.4;">
          ${
            isAr
              ? `تم الحفاظ على ملفات الحفظ وأزرار لوحة المفاتيح والتفعيل (${importedPrefs ? 'تم استيراد تفضيلات الترقية' : 'جاهز'}). العناصر: ${items}`
              : `Saves, keyboard bindings, and activation were kept safe (${importedPrefs ? 'bridge preferences imported' : 'verified'}). Items: ${items}`
          }
        </div>
        ${
          status.warnings.length > 0
            ? `<div class="vc-banner is-warn" style="padding:5px 9px;font-size:11px;">${status.warnings.map((w) => esc(w)).join(' · ')}</div>`
            : ''
        }
      </section>
    `

    container.querySelector('#migDismissBtn')?.addEventListener('click', () => {
      dismissed = true
      try {
        sessionStorage.setItem(DISMISS_KEY, '1')
      } catch {
        // ignore storage errors
      }
      render()
    })
  }

  render()
  if (!opts?.initialStatus) {
    void safeMigrationStatus().then((next) => {
      if (disposed) return
      status = next
      render()
    })
  }

  return () => {
    disposed = true
  }
}
