import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open, save } from '@tauri-apps/plugin-dialog'
import { getLang, tHtml } from '../i18n/index'
import { applyThemeToDocument, normalizeThemePreset, SUPPORTED_THEME_PRESETS, type ThemePresetId } from '../palette'
import type { SetupSelfUpdateInfo } from '../update-ui'
import type {
  ActivationStatus,
  BatchFixReport,
  ClassicSwitchOptions,
  ClassicSwitchResult,
  EngineEnsureResult,
  GameUpdateStatus,
  LegacyCompatProgress,
  LegacyCompatStatus,
  Package,
  PreviousPortRollbackStatus,
  RuntimeProgress,
  SaveSource,
  SetupCheck,
  ShellViewContext,
  SteamShortcutResult,
  SteamStatus,
  VcppInstallResult,
  VerifyRepairReport,
} from '../types'

const THEME_META: Record<ThemePresetId, { en: string; ar: string; swatches: [string, string, string] }> = {
  dukkan: { en: 'Dukkan Studio', ar: 'استوديو دكّان', swatches: ['#060914', '#3b82f6', '#ec4899'] },
  'vice-dusk': { en: 'Vice City Dusk', ar: 'غسق فايس سيتي', swatches: ['#060914', '#ff4d94', '#ff8c5a'] },
  'leonida-keys': { en: 'Leonida Keys', ar: 'جزر ليونيدا', swatches: ['#041016', '#06b6d4', '#f59e0b'] },
  'jason-lucia': { en: 'Jason & Lucia', ar: 'جيسون ولوسيا', swatches: ['#0b060d', '#f43f5e', '#fb923c'] },
}

interface RawStorageItem {
  id: string
  path: string
  bytes: number
  kind?: string
  rollbackProtected?: boolean
}

interface RawStorageScan {
  items?: RawStorageItem[]
  totalReclaimableBytes?: number
}

interface RawStorageCleanResult {
  deletedIds?: string[]
  reclaimedBytes?: number
  skippedRollbackProtected?: number
  errors?: string[]
}

const MANIFEST_URL = 'https://cdn.dukkangames.com/data/data-manifest.json'

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

function fmtSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB']
  let val = bytes
  let i = 0
  while (val >= 1024 && i < units.length - 1) {
    val /= 1024
    i += 1
  }
  return `${val.toFixed(i === 0 ? 0 : 1)} ${units[i]}`
}

export function mountSystemView(container: HTMLElement, ctx: ShellViewContext): () => void {
  let disposed = false
  let busy = false
  let statusMsg = ''
  let errorMsg = ''

  let activation: ActivationStatus | null = null
  let runtimes: Package[] = []
  let rtBusy = false
  let rtProgress: RuntimeProgress | null = null
  let unlistenRt: UnlistenFn | null = null
  let checks: SetupCheck[] = []
  let saveSources: SaveSource[] = []
  let scan: RawStorageScan | null = null
  let selectedStorageIds = new Set<string>()
  let confirmCleanOpen = false
  let steam: SteamStatus | null = null
  let logOpen = false
  let logText = ''
  let reportText = ''
  let engineInfo = ''
  let engineBusy = false
  let engineProgressMsg = ''
  let engineProgressPct: number | null = null
  let unlistenEngine: UnlistenFn | null = null
  let rollbackStatus: PreviousPortRollbackStatus | null = null
  let compatStatus: LegacyCompatStatus | null = null
  let classicBusy = false
  let classicRestoreShortcuts = true
  let classicErrorHtml: string | null = null
  let classicNotice: string | null = null
  let classicProgress: LegacyCompatProgress | null = null
  let unlistenCompat: UnlistenFn | null = null
  let launcherUpdate: SetupSelfUpdateInfo | null = null
  let launcherUpdateBusy = false
  let gameUpdate: GameUpdateStatus | null = null

  const notify = (msg: string, isErr = false) => {
    if (isErr) {
      errorMsg = msg
      statusMsg = ''
    } else {
      statusMsg = msg
      errorMsg = ''
    }
    if (!disposed) render()
  }

  const refreshLog = async () => {
    try {
      logText = await invoke<string>('get_engine_log_tail', { maxLines: 160 })
    } catch {
      logText = ''
    }
    if (!disposed) render()
  }

  const kindLabel = (kind: string | undefined, isAr: boolean): string => {
    switch (kind) {
      case 'supersededCache':
        return isAr ? 'كاش مظللات قديم' : 'Old shader cache'
      case 'tempDir':
        return isAr ? 'ملفات مؤقتة' : 'Temp folder'
      case 'staleDownload':
        return isAr ? 'تنزيل غير مكتمل' : 'Stale download'
      case 'rotatedLog':
        return isAr ? 'سجلات قديمة' : 'Old logs'
      case 'quarantine':
        return isAr ? 'ملفات معزولة قديمة' : 'Quarantined files'
      default:
        return isAr ? 'ملفات قابلة للتنظيف' : 'Unused files'
    }
  }

  const render = () => {
    if (disposed) return
    const isAr = getLang() === 'ar'
    const scanItems = scan?.items ?? []
    const selectableItems = scanItems.filter((item) => !item.rollbackProtected)
    const selectedItems = selectableItems.filter((item) => selectedStorageIds.has(item.id))
    const selectedBytes = selectedItems.reduce((sum, item) => sum + (Number.isFinite(item.bytes) ? item.bytes : 0), 0)
    const reclaimable = scan?.totalReclaimableBytes ?? 0
    const fixableCount = checks.filter((c) => c.status !== 'ok' && c.fix && !['driver', 'preset', 'nvprofile'].includes(c.id)).length
    const reqRuntimes = runtimes.filter((r) => !r.optional)
    const verifiedRuntimes = reqRuntimes.filter((r) => r.status === 'Verified').length
    const rtPct = rtProgress && rtProgress.total && rtProgress.total > 0
      ? Math.min(100, Math.round((rtProgress.bytes / rtProgress.total) * 100))
      : null
    const toastHostHtml =
      errorMsg || statusMsg
        ? `<div class="vc-toast-host" aria-live="polite"><div class="vc-toast ${errorMsg ? 'is-danger' : 'is-ok'}" dir="auto" role="status">${esc(errorMsg || statusMsg)}</div></div>`
        : ''

    container.innerHTML = `
      <div class="vc-stack" dir="${isAr ? 'rtl' : 'ltr'}" style="gap:10px;">
        ${toastHostHtml}

        <div class="sys-grid-compact">
        <!-- 1. Game Components & Drivers + Auto-Detect Game -->
        <section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'مكوّنات اللعبة والتعريفات' : 'Game Components & Drivers'}</h2>
              <p class="vc-card-sub">${isAr ? `${bdi('DLSS, XeSS, FSR, Streamline, D3D12 & SDL3')} — تحقق وتنزيل تلقائي.` : 'DLSS, XeSS, FSR, Streamline, D3D12 & SDL3 — verified automatically.'}</p>
            </div>
            <span class="vc-badge ${reqRuntimes.length > 0 && verifiedRuntimes === reqRuntimes.length ? 'vc-badge-ok' : 'vc-badge-warn'}">${bdi(`${verifiedRuntimes} / ${reqRuntimes.length}`)}</span>
          </div>
          <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
            <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysInstallAllRt" ${busy || rtBusy ? 'disabled' : ''}>${rtBusy ? (isAr ? 'جارٍ التحميل…' : 'Installing…') : (isAr ? 'تثبيت / فحص الكل' : 'Install / Verify All')}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysAutoDetectGame" ${busy ? 'disabled' : ''}>${isAr ? 'كشف ملفات اللعبة' : 'Auto-Detect Game'}</button>
          </div>
          ${ctx.config.paths.gameDir ? `<p class="vc-card-sub" style="margin:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;" title="${esc(ctx.config.paths.gameDir)}">${isAr ? 'المجلد:' : 'Folder:'} ${bdi(ctx.config.paths.gameDir)}</p>` : ''}
          ${rtBusy ? `<div><div class="vc-progress-track"><div class="vc-progress-fill" style="width:${rtPct ?? 40}%"></div></div><div style="font-size:11px;color:#cbd5e1;margin-top:3px;">${esc(rtProgress?.message || (isAr ? 'جارٍ التجهيز…' : 'Working…'))}</div></div>` : ''}
        </section>

        <!-- 2. Saves Vault -->
        <section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'خزنة الحفظ والنسخ الاحتياطي' : 'Saves Vault & Backups'}</h2>
              <p class="vc-card-sub">${isAr ? 'ملفات الحفظ محمية دائماً عند التحديث أو التنظيف.' : 'Your savegames stay protected across every update and cleanup.'}</p>
            </div>
            <span class="vc-badge vc-badge-ok">${isAr ? 'محمي' : 'Protected'}</span>
          </div>
          <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
            <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysBackupSaves" ${busy ? 'disabled' : ''}>${isAr ? 'نسخ احتياطي' : 'Backup Saves'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysRestoreSaves" ${busy ? 'disabled' : ''}>${isAr ? 'استعادة' : 'Restore'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysFindSaves" ${busy ? 'disabled' : ''}>${isAr ? 'بحث عن قديم' : 'Find Older'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="saves">${isAr ? 'فتح المجلد' : 'Open Folder'}</button>
          </div>
          ${
            saveSources.length > 0
              ? `<div class="vc-stack" style="gap:6px;margin-top:4px;">
                  ${saveSources
                    .map(
                      (src) => `<div class="vc-row-between" style="padding:7px 10px;border-radius:9px;background:rgba(255,255,255,0.035);border:1px solid var(--vc-border);font-size:12px;">
                        <span>${esc(src.label)} · ${isAr ? `${bdi(String(src.slots))} خانات` : bdi(`${src.slots} slots`)}</span>
                        <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-import-save="${esc(src.dataDir)}">${isAr ? 'استيراد' : 'Import'}</button>
                      </div>`,
                    )
                    .join('')}
                </div>`
              : ''
          }
        </section>

        <!-- 3. PC Health & Fixes -->
        <section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'صحة الجهاز وإصلاحات سريعة' : 'PC Health & 1-Click Fixes'}</h2>
              <p class="vc-card-sub">${isAr ? 'إصلاح الإعدادات الشائعة التي تسبب التقطيع أو الانهيار.' : 'Fix common Windows settings that cause crashes or stutters.'}</p>
            </div>
            <span class="vc-badge ${checks.length === 0 ? 'vc-badge-muted' : fixableCount > 0 ? 'vc-badge-warn' : 'vc-badge-ok'}">${checks.length === 0 ? (isAr ? 'جاهز' : 'Ready') : fixableCount > 0 ? (isAr ? `${fixableCount} إصلاح` : `${fixableCount} fix`) : (isAr ? 'سليم' : 'OK')}</span>
          </div>
          <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysRecheckPc" ${busy ? 'disabled' : ''}>${isAr ? 'فحص الجهاز' : 'Check PC'}</button>
            ${fixableCount > 0 ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysFixAll" ${busy ? 'disabled' : ''}>${isAr ? 'إصلاح الكل' : 'Fix All'} (${fixableCount})</button>` : ''}
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysInstallVc" ${busy ? 'disabled' : ''}>${isAr ? `تثبيت ${bdi('VC++')}` : 'Install VC++'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysLargePages" ${busy ? 'disabled' : ''}>${isAr ? 'تحسين الذاكرة' : 'Memory Boost'}</button>
          </div>
          ${
            checks.length > 0
              ? `<div class="vc-stack" style="gap:6px;margin-top:4px;">
                  ${checks
                    .map((c) => {
                      const cls = c.status === 'ok' ? 'vc-badge-ok' : c.status === 'bad' ? 'vc-badge-danger' : 'vc-badge-warn'
                      const statusLabel = c.status === 'ok'
                        ? (isAr ? 'سليم' : 'OK')
                        : c.status === 'bad'
                          ? (isAr ? 'مشكلة' : 'BAD')
                          : (isAr ? 'تحذير' : 'WARN')
                      return `<div class="vc-row-between" style="padding:8px 10px;border-radius:9px;background:rgba(255,255,255,0.03);border:1px solid var(--vc-border);font-size:12px;">
                        <div style="min-width:0;flex:1;">
                          <strong>${esc(c.title)}</strong>
                          <div style="font-size:11px;color:var(--vc-fg-subtle);">${esc(c.detail)}</div>
                        </div>
                        <div class="vc-row" style="gap:6px;">
                          ${c.fix && c.status !== 'ok' ? `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-pc-fix="${esc(c.id)}">${esc(c.fix)}</button>` : ''}
                          <span class="vc-badge ${cls}">${esc(statusLabel)}</span>
                        </div>
                      </div>`
                    })
                    .join('')}
                </div>`
              : ''
          }
        </section>

        <!-- 4. Storage & Safe Cache Cleaner + Quick Folders -->
        <section class="vc-card">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'التخزين وتنظيف الكاش الآمن' : 'Storage & Safe Cache Cleaner'}</h2>
              <p class="vc-card-sub">${isAr ? 'يحذف فقط المظللات القديمة والملفات المؤقتة بأمان.' : 'Removes only old shaders and temp files — never touches saves.'}</p>
            </div>
            <div class="vc-row" style="gap:6px;flex-shrink:0;">
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysScanStorage" ${busy ? 'disabled' : ''}>${isAr ? 'فحص المساحة' : 'Scan Files'}</button>
              ${selectedItems.length > 0 && !confirmCleanOpen ? `<button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="sysCleanStorage" ${busy ? 'disabled' : ''}>${isAr ? 'تنظيف' : 'Clean'} (${bdi(fmtSize(selectedBytes))})</button>` : ''}
            </div>
          </div>
          ${
            scan
              ? `<p style="font-size:12px;margin:0;">${isAr ? 'المساحة القابلة للاسترداد بأمان:' : 'Safely reclaimable:'} <strong>${bdi(fmtSize(reclaimable))}</strong>${selectableItems.length > 0 ? ` · ${isAr ? `محدد: ${selectedItems.length} / ${selectableItems.length}` : `Selected: ${selectedItems.length} / ${selectableItems.length}`}` : ''}</p>
                 ${
                   scanItems.length > 0
                     ? `<div class="vc-stack" style="gap:5px;">
                         ${scanItems
                           .map((item) => {
                             const lockedItem = Boolean(item.rollbackProtected)
                             const checked = !lockedItem && selectedStorageIds.has(item.id)
                             return `<label class="vc-row-between" style="gap:8px;padding:6px 10px;border-radius:9px;background:rgba(255,255,255,0.03);border:1px solid var(--vc-border);font-size:12px;cursor:${lockedItem ? 'not-allowed' : 'pointer'};">
                               <span class="vc-row" style="gap:8px;min-width:0;flex:1;flex-wrap:nowrap;">
                                 <input type="checkbox" data-storage-id="${esc(item.id)}" ${checked ? 'checked' : ''} ${lockedItem || busy ? 'disabled' : ''} />
                                 <span style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">
                                   <strong>${esc(kindLabel(item.kind, isAr))}</strong> · ${bdi(item.path)}
                                 </span>
                               </span>
                               <span class="vc-row" style="gap:6px;flex-shrink:0;">
                                 ${lockedItem ? `<span class="vc-badge vc-badge-warn">${isAr ? 'محمي للاسترجاع' : 'Rollback-protected'}</span>` : ''}
                                 <span class="vc-badge">${bdi(fmtSize(item.bytes))}</span>
                               </span>
                             </label>`
                           })
                           .join('')}
                       </div>`
                     : `<p class="vc-card-sub" style="margin:0;">${isAr ? 'لا توجد ملفات غير مستخدمة حالياً.' : 'No unused files found.'}</p>`
                 }
                 ${
                   confirmCleanOpen && selectedItems.length > 0
                     ? `<div class="vc-banner is-danger">
                         <div class="vc-row-between" style="gap:8px;flex-wrap:wrap;">
                           <span>${isAr ? `تأكيد حذف ${selectedItems.length} عنصر (${bdi(fmtSize(selectedBytes))})؟ لن يتم لمس الحفظ أو الإعدادات.` : `Delete ${selectedItems.length} selected item(s) (${bdi(fmtSize(selectedBytes))})? Saves and settings stay untouched.`}</span>
                           <div class="vc-row" style="gap:6px;">
                             <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCancelCleanStorage" ${busy ? 'disabled' : ''}>${isAr ? 'إلغاء' : 'Cancel'}</button>
                             <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="sysConfirmCleanStorage" ${busy ? 'disabled' : ''}>${isAr ? 'تأكيد التنظيف' : 'Confirm Clean'}</button>
                           </div>
                         </div>
                       </div>`
                     : ''
                 }`
              : ''
          }
          <div class="vc-row" style="gap:5px;flex-wrap:wrap;">
            <span style="font-size:11px;color:var(--vc-fg-subtle);">${isAr ? 'المجلدات:' : 'Folders:'}</span>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="game">${isAr ? 'اللعبة' : 'Game'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="engine">${isAr ? 'المحرك' : 'Engine'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="cache">${isAr ? 'الكاش' : 'Cache'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="saves">${isAr ? 'الحفظ' : 'Saves'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="mods">${isAr ? 'المودات' : 'Mods'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="logs">${isAr ? 'السجلات' : 'Logs'}</button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="launcher">${isAr ? 'المشغّل' : 'Launcher'}</button>
          </div>
          ${ctx.config.paths.cacheDir ? `<p class="vc-card-sub" style="margin:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;" title="${esc(ctx.config.paths.cacheDir)}">${isAr ? 'كاش المظللات:' : 'Shader Cache:'} ${bdi(ctx.config.paths.cacheDir)}</p>` : ''}
        </section>

        <!-- 5. Activation, Game Files, Updates, Steam & Live Log -->
        <section class="vc-card is-wide">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'التفعيل، التحديثات وسجل الدعم' : 'Activation, Updates & Support Log'}</h2>
              <p class="vc-card-sub">${isAr ? 'فحص ملفات اللعبة، إدارة Steam، تحديث المحرك أو إنشاء تقرير دعم.' : 'Verify game files, manage Steam, check updates, or inspect the engine log.'}</p>
            </div>
            <span class="vc-badge ${activation?.valid ? 'vc-badge-ok' : 'vc-badge-warn'}">${activation?.valid ? (isAr ? 'مفعّل' : 'Activated') : (isAr ? 'غير مفعّل' : 'Not Activated')}</span>
          </div>

          <div class="vc-stack" style="gap:6px;">
            <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysVerifyGame" ${busy ? 'disabled' : ''}>${isAr ? 'فحص وإصلاح اللعبة' : 'Verify & Repair Game'}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCheckLauncherUpdate" ${busy || launcherUpdateBusy ? 'disabled' : ''}>${launcherUpdateBusy ? (isAr ? 'جارٍ التحديث…' : 'Updating…') : (isAr ? 'فحص تحديث المشغّل' : 'Check Launcher Update')}</button>
              ${launcherUpdate?.updateAvailable && launcherUpdate.verifiedSignature ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysInstallLauncherUpdate" ${busy || launcherUpdateBusy ? 'disabled' : ''}>${isAr ? `تثبيت v${esc(launcherUpdate.latestVersion)}` : `Install v${esc(launcherUpdate.latestVersion)}`}</button>` : ''}
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCheckGameUpdate" ${busy ? 'disabled' : ''}>${isAr ? 'فحص تحديث بيانات اللعبة' : 'Check Game Data Update'}</button>
              ${gameUpdate?.updateAvailable ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysLaunchSetupUpdater" ${busy ? 'disabled' : ''}>${gameUpdate.setupExeFound ? (isAr ? 'تشغيل محدّث اللعبة' : 'Run Game Updater') : (isAr ? 'فتح دليل التحديث' : 'Open Update Guide')}</button>` : ''}
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCheckEngine" ${busy || engineBusy ? 'disabled' : ''}>${isAr ? 'فحص تحديث المحرك' : 'Check Engine Update'}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysEnsureEngine" ${busy || engineBusy ? 'disabled' : ''}>${engineBusy ? (isAr ? 'جارٍ تحديث المحرك…' : 'Updating Engine…') : (isAr ? 'تحديث / إصلاح المحرك' : 'Update / Repair Engine')}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysOpenWizard">${isAr ? 'إعادة فتح المعالج' : 'Re-open Setup Wizard'}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysWhatsNew">${tHtml('ovh.system.whatsNewBtn')}</button>
            </div>
            ${engineBusy ? `<div><div class="vc-progress-track"><div class="vc-progress-fill" style="width:${engineProgressPct ?? 38}%"></div></div><div style="font-size:11px;color:#cbd5e1;margin-top:3px;">${esc(engineProgressMsg || (isAr ? 'جارٍ تنزيل والتحقق من المحرك…' : 'Downloading & verifying engine…'))}</div></div>` : ''}
            <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysBuildDiag">${isAr ? 'تقرير مساعدة' : 'Create Help Report'}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysSteamBtn" ${!steam?.installed ? `disabled title="${esc(isAr ? 'Steam غير مثبّت على هذا الجهاز.' : 'Steam is not installed on this PC.')}"` : ''}>${steam?.added ? (isAr ? `إزالة من ${bdi('Steam')}` : 'Remove from Steam') : (isAr ? `إضافة إلى ${bdi('Steam')}` : 'Add to Steam')}</button>
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysToggleLog">${logOpen ? (isAr ? '▾ إخفاء سجل المحرك' : '▾ Hide Engine Log') : (isAr ? '▸ سجل المحرك' : '▸ Live Engine Log')}</button>
              ${
                logOpen
                  ? `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysRefreshLog">${isAr ? 'تحديث' : 'Refresh'}</button>
                     <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCopyLog">${isAr ? 'نسخ' : 'Copy'}</button>`
                  : ''
              }
            </div>
          </div>
          ${!steam?.installed ? `<p class="vc-card-sub" style="margin:0;">${isAr ? `خيار ${bdi('Steam')} معطّل لأن ${bdi('Steam')} غير مثبّت على هذا الجهاز.` : 'Steam shortcut is disabled because Steam was not detected on this PC.'}</p>` : ''}
          ${
            launcherUpdate
              ? `<p class="vc-card-sub" dir="auto" style="margin:0;">${
                  launcherUpdate.updateAvailable
                    ? (isAr
                        ? `تحديث المشغّل: ${bdi(`v${launcherUpdate.currentVersion} → v${launcherUpdate.latestVersion}`)} · ${launcherUpdate.verifiedSignature ? 'موثّق' : 'غير موثّق'}`
                        : `Launcher update: ${bdi(`v${launcherUpdate.currentVersion} → v${launcherUpdate.latestVersion}`)} · ${launcherUpdate.verifiedSignature ? 'Signature verified' : 'Unverified'}`)
                    : (isAr
                        ? `المشغّل محدّث (${bdi(`v${launcherUpdate.currentVersion}`)})`
                        : `Launcher up to date (${bdi(`v${launcherUpdate.currentVersion}`)})`)
                }</p>`
              : ''
          }
          ${
            gameUpdate
              ? `<p class="vc-card-sub" dir="auto" style="margin:0;">${
                  gameUpdate.updateAvailable
                    ? (isAr
                        ? `تحديث بيانات اللعبة متاح: ${bdi(gameUpdate.installedVersion ?? '—')} → ${bdi(gameUpdate.latestVersion)}`
                        : `Game data update available: ${bdi(gameUpdate.installedVersion ?? '—')} → ${bdi(gameUpdate.latestVersion)}`)
                    : (isAr
                        ? `بيانات اللعبة محدثة (${bdi(gameUpdate.latestVersion)})`
                        : `Game data up to date (${bdi(gameUpdate.latestVersion)})`)
                }</p>`
              : ''
          }
          ${engineInfo ? `<p class="vc-card-sub" dir="auto" style="margin:0;">${esc(engineInfo)}</p>` : ''}
          ${reportText ? `<pre class="vc-console" style="margin:4px 0 0;">${esc(reportText)}</pre>` : ''}
          ${
            logOpen
              ? `<pre class="vc-console" style="margin:4px 0 0;">${esc(logText || (isAr ? 'لا توجد سجلات محرك بعد.' : 'No engine log entries yet.'))}</pre>`
              : ''
          }
        </section>

        <!-- 6. Switch to Classic (v0.8.0) -->
        <section class="vc-card is-wide">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${tHtml('ovh.compat.classicTitle')}</h2>
              <p class="vc-card-sub">${tHtml('ovh.compat.classicSubtitle')}</p>
            </div>
            <span class="vc-badge ${rollbackStatus?.available || compatStatus?.installed ? 'vc-badge-ok' : 'vc-badge-muted'}">${rollbackStatus === null && compatStatus === null ? (isAr ? 'جارٍ الفحص…' : 'Checking…') : bdi(rollbackStatus?.sourceVersion || compatStatus?.tag || 'v0.8.0')}</span>
          </div>
          <div class="vc-stack" style="gap:8px;">
            <div class="vc-row" style="gap:8px;flex-wrap:wrap;align-items:center;">
              <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysOpenClassicDialog" ${busy || classicBusy ? 'disabled' : ''}>${classicBusy ? tHtml('ovh.compat.classicBusy') : rollbackStatus?.available && rollbackStatus.sourceVersion ? tHtml('ovh.compat.classicBtnDetected', { ver: rollbackStatus.sourceVersion }) : tHtml('ovh.compat.classicBtn')}</button>
            </div>
            ${
              classicBusy
                ? `<div class="v31-compat-progress" id="sysClassicProgress">
                    <div class="vc-progress-track">
                      <div class="vc-progress-fill" id="sysClassicProgressFill" style="width:${Math.max(4, Math.min(100, classicProgress?.percent ?? 12))}%;"></div>
                    </div>
                    <p class="v31-compat-progress-msg" id="sysClassicProgressMsg">${esc(classicProgress?.message || classicProgress?.stage || (isAr ? 'جارٍ التجهيز…' : 'Preparing…'))}</p>
                  </div>`
                : ''
            }
            ${classicNotice ? `<div class="vc-banner is-ok v31-compat-msg">${classicNotice}</div>` : ''}
            ${
              classicErrorHtml
                ? `<div class="vc-banner is-warn v31-compat-msg">
                    <div>${classicErrorHtml}</div>
                    <div class="vc-row" style="gap:10px;flex-wrap:wrap;align-items:center;margin-top:6px;">
                      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysClassicRetryBtn" ${busy || classicBusy ? 'disabled' : ''}>${tHtml('ovh.compat.classicRetry')}</button>
                      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysClassicFallbackReleases" style="opacity:0.85;">${tHtml('ovh.compat.classicFallbackLink')}</button>
                      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysClassicFallbackGuide" style="opacity:0.85;">${tHtml('ovh.compat.classicFallbackGuide')}</button>
                    </div>
                  </div>`
                : ''
            }
          </div>
        </section>

        <!-- 7. Appearance Theme -->
        <section class="vc-card is-wide">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? 'مظهر المشغّل' : 'Appearance Theme'}</h2>
              <p class="vc-card-sub">${isAr ? 'اختر سمة الألوان المفضلة لديك — تُحفظ تلقائياً.' : 'Choose your preferred color palette — saved automatically.'}</p>
            </div>
            <span class="vc-badge vc-badge-accent">${esc(isAr ? THEME_META[normalizeThemePreset(ctx.config.theme?.preset)].ar : THEME_META[normalizeThemePreset(ctx.config.theme?.preset)].en)}</span>
          </div>
          <div class="sys-theme-grid">
            ${SUPPORTED_THEME_PRESETS.map((presetId) => {
              const meta = THEME_META[presetId]
              const active = normalizeThemePreset(ctx.config.theme?.preset) === presetId
              return `<button type="button" class="sys-theme-btn${active ? ' is-active' : ''}" data-sys-theme="${esc(presetId)}" aria-pressed="${active ? 'true' : 'false'}">
                <span>${esc(isAr ? meta.ar : meta.en)}</span>
                <span class="sys-theme-dots" aria-hidden="true">
                  ${meta.swatches.map((hex) => `<span class="sys-theme-dot" style="background:${hex}"></span>`).join('')}
                </span>
              </button>`
            }).join('')}
          </div>
        </section>
        </div>
      </div>
      <dialog id="sysClassicDialog" class="vc-confirm-dialog" dir="${isAr ? 'rtl' : 'ltr'}" aria-labelledby="sysClassicDialogTitle">
        <h1 id="sysClassicDialogTitle">${tHtml('ovh.compat.classicDialogTitle')}</h1>
        <ul class="vc-confirm-dialog-list">
          <li>${tHtml('ovh.compat.classicAcceptSaves')}</li>
          <li>${tHtml('ovh.compat.classicAcceptKeepV3')}</li>
          ${!rollbackStatus?.available && !compatStatus?.installed ? `<li>${tHtml('ovh.compat.classicAcceptSpace')}</li>` : ''}
        </ul>
        <label class="vc-confirm-dialog-check">
          <input type="checkbox" id="sysClassicShortcutsChk" ${classicRestoreShortcuts ? 'checked' : ''} />
          <span>${tHtml('ovh.compat.classicShortcutLabel')}</span>
        </label>
        <form method="dialog" class="vc-confirm-dialog-actions">
          <button type="submit" value="cancel" class="vc-btn vc-btn-ghost vc-btn-sm" autofocus>${tHtml('ovh.compat.classicCancel')}</button>
          <button type="submit" value="confirm" class="vc-btn vc-btn-primary vc-btn-sm">${tHtml('ovh.compat.classicAcceptConfirm')}</button>
        </form>
      </dialog>
    `

    container.querySelectorAll<HTMLButtonElement>('[data-open-folder]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const kind = btn.dataset.openFolder
        if (kind) void invoke('open_folder', { kind }).catch((e) => notify(String(e), true))
      })
    })

    container.querySelector('#sysInstallAllRt')?.addEventListener('click', async () => {
      rtBusy = true
      rtProgress = null
      render()
      try {
        runtimes = await invoke<Package[]>('install_runtimes', {
          larpExe: ctx.config.paths.larpExe,
          id: null,
        })
        const allReqVerified = runtimes.every((r) => r.optional || r.status === 'Verified')
        if (allReqVerified) {
          notify(isAr ? 'جميع مكوّنات اللعبة الأساسية مثبّتة وموثّقة!' : 'All required game components are installed & verified!')
        } else {
          const missing = runtimes.filter((r) => !r.optional && r.status !== 'Verified').length
          notify(isAr ? `اكتمل الفحص لكن بقي ${missing} مكوّن غير موثّق.` : `Verification finished, but ${missing} required component(s) are still not verified.`, true)
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        rtBusy = false
        rtProgress = null
        if (!disposed) render()
      }
    })

    container.querySelector('#sysAutoDetectGame')?.addEventListener('click', async () => {
      busy = true
      render()
      try {
        const found = await invoke<string | null>('auto_find_game_dir')
        if (found) {
          ctx.setConfig({ ...ctx.config, paths: { ...ctx.config.paths, gameDir: found } })
          await ctx.saveConfig()
          notify(isAr ? `تم العثور على اللعبة: ${found}` : `Game detected: ${found}`)
        } else {
          notify(isAr ? 'لم يتم العثور على مجلد اللعبة تلقائياً.' : 'Could not auto-detect game files.', true)
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysBackupSaves')?.addEventListener('click', async () => {
      try {
        const dest = await save({ defaultPath: 'GTA6-Saves-Backup.zip', filters: [{ name: 'ZIP', extensions: ['zip'] }] })
        if (!dest) return
        await invoke('backup_saves', { dataDir: ctx.config.paths.dataDir, destZip: dest })
        notify(isAr ? 'تم إنشاء نسخة احتياطية للحفظ.' : 'Saves backed up cleanly.')
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysRestoreSaves')?.addEventListener('click', async () => {
      try {
        const src = await open({ multiple: false, filters: [{ name: 'ZIP', extensions: ['zip'] }] })
        if (typeof src !== 'string' || !src) return
        await invoke('restore_saves', { srcZip: src, dataDir: ctx.config.paths.dataDir })
        notify(isAr ? 'تمت استعادة ملفات الحفظ.' : 'Saves restored successfully.')
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysFindSaves')?.addEventListener('click', async () => {
      try {
        saveSources = await invoke<SaveSource[]>('find_saves', {
          dataDir: ctx.config.paths.dataDir,
          extra: ctx.config.paths.gameDir || null,
        })
        notify(saveSources.length ? (isAr ? `تم العثور على ${saveSources.length} مصادر.` : `Found ${saveSources.length} save source(s).`) : (isAr ? 'لم يتم العثور على حفظ قديم.' : 'No older saves found.'))
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelectorAll<HTMLButtonElement>('[data-import-save]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const srcDir = btn.dataset.importSave
        if (!srcDir) return
        try {
          await invoke('import_saves', { source: srcDir, dataDir: ctx.config.paths.dataDir })
          notify(isAr ? 'تم استيراد ملفات الحفظ.' : 'Saves imported safely.')
        } catch (e) {
          notify(String(e), true)
        }
      })
    })

    container.querySelector('#sysRecheckPc')?.addEventListener('click', async () => {
      busy = true
      render()
      try {
        checks = await invoke<SetupCheck[]>('pc_checks', {
          config: ctx.config,
          console: ctx.config.launch.console || null,
          texture: null,
        })
      } catch (e) {
        errorMsg = String(e)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysFixAll')?.addEventListener('click', async () => {
      busy = true
      render()
      try {
        const ids = checks
          .filter((c) => c.status !== 'ok' && c.fix && !['driver', 'preset', 'nvprofile'].includes(c.id))
          .map((c) => c.id)
        const batch = await invoke<BatchFixReport>('pc_fix_batch', { config: ctx.config, ids })
        checks = await invoke<SetupCheck[]>('pc_checks', {
          config: ctx.config,
          console: ctx.config.launch.console || null,
          texture: null,
        })
        if (batch?.failed && batch.failed.length > 0) {
          const detail = batch.failed.map((f) => `${f.id}: ${f.error}`).join(', ')
          notify(
            isAr ? `تعذّر تطبيق ${batch.failed.length} إصلاحات (${detail}).` : `${batch.failed.length} fix(es) failed (${detail}).`,
            true,
          )
        } else {
          notify(
            batch?.rebootNeeded
              ? (isAr ? 'تم تطبيق الإصلاحات — يُنصح بإعادة تشغيل الجهاز.' : 'Fixes applied — restart recommended.')
              : (isAr ? 'تم تطبيق الإصلاحات المتاحة.' : 'Available fixes applied.'),
          )
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelectorAll<HTMLButtonElement>('[data-pc-fix]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const id = btn.dataset.pcFix
        if (!id) return
        try {
          await invoke('pc_fix', { config: ctx.config, id })
          checks = await invoke<SetupCheck[]>('pc_checks', {
            config: ctx.config,
            console: ctx.config.launch.console || null,
            texture: null,
          })
          notify(isAr ? 'تم تطبيق الإصلاح.' : 'Fix applied.')
        } catch (e) {
          notify(String(e), true)
        }
      })
    })

    container.querySelector('#sysInstallVc')?.addEventListener('click', async () => {
      try {
        const res = await invoke<VcppInstallResult>('install_vcpp_runtime')
        if (!res?.ok || res.cancelled) {
          notify((isAr ? res?.messageAr : res?.messageEn) || (isAr ? 'لم يكتمل تثبيت VC++.' : 'VC++ install did not complete.'), true)
        } else {
          notify((isAr ? res.messageAr : res.messageEn) || (isAr ? 'تم تثبيت حزمة VC++.' : 'VC++ Runtime installed.'))
        }
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysLargePages')?.addEventListener('click', async () => {
      try {
        const msg = await invoke<string>('preflight_enable_large_pages', { ramGb: null })
        notify(msg || (isAr ? 'تم تفعيل تحسين الذاكرة.' : 'Memory boost enabled.'))
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysScanStorage')?.addEventListener('click', async () => {
      busy = true
      confirmCleanOpen = false
      render()
      try {
        scan = await invoke<RawStorageScan>('storage_scan', { portDir: ctx.launchModeInfo?.portDir || null })
        selectedStorageIds = new Set(
          (scan?.items ?? []).filter((item) => !item.rollbackProtected).map((item) => item.id),
        )
      } catch (e) {
        errorMsg = String(e)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelectorAll<HTMLInputElement>('[data-storage-id]').forEach((input) => {
      input.addEventListener('change', () => {
        const id = input.dataset.storageId
        if (!id) return
        if (input.checked) {
          selectedStorageIds.add(id)
        } else {
          selectedStorageIds.delete(id)
        }
        if (selectedStorageIds.size === 0) confirmCleanOpen = false
        render()
      })
    })

    container.querySelector('#sysCleanStorage')?.addEventListener('click', () => {
      if (selectedStorageIds.size === 0) return
      confirmCleanOpen = true
      render()
    })

    container.querySelector('#sysCancelCleanStorage')?.addEventListener('click', () => {
      confirmCleanOpen = false
      render()
    })

    container.querySelector('#sysConfirmCleanStorage')?.addEventListener('click', async () => {
      const ids = Array.from(selectedStorageIds)
      if (ids.length === 0) return
      busy = true
      confirmCleanOpen = false
      render()
      try {
        const res = await invoke<RawStorageCleanResult>('storage_clean', {
          request: { ids, includeRollbackProtected: false },
          portDir: ctx.launchModeInfo?.portDir || null,
        })
        const freed = fmtSize(res?.reclaimedBytes ?? 0)
        scan = await invoke<RawStorageScan>('storage_scan', { portDir: ctx.launchModeInfo?.portDir || null })
        selectedStorageIds = new Set(
          (scan?.items ?? []).filter((item) => !item.rollbackProtected).map((item) => item.id),
        )
        const hasErrors = Boolean(res?.errors?.length)
        const errSuffix = hasErrors
          ? (isAr ? ` (${res!.errors!.length} أخطاء)` : ` (${res!.errors!.length} error(s))`)
          : ''
        notify(
          isAr
            ? `تم تحرير ${freed} بأمان${errSuffix}.`
            : `Freed ${freed} safely${errSuffix}.`,
          hasErrors,
        )
      } catch (e) {
        notify(String(e), true)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysVerifyGame')?.addEventListener('click', async () => {
      if (!ctx.config.paths.gameDir) {
        notify(isAr ? 'حدد مجلد اللعبة أولاً.' : 'Set your game folder first.', true)
        return
      }
      busy = true
      render()
      try {
        const rep = await invoke<VerifyRepairReport>('verify_or_repair_data', {
          manifestUrl: MANIFEST_URL,
          targetDir: ctx.config.paths.gameDir,
          refetchMissing: true,
        })
        if (rep?.cancelled) {
          notify((isAr ? rep.messageAr : rep.messageEn) || (isAr ? 'تم إلغاء الفحص.' : 'Verification cancelled.'), true)
        } else if (!rep?.ok) {
          notify((isAr ? rep?.messageAr : rep?.messageEn) || (isAr ? 'تعذّر إصلاح بعض ملفات اللعبة.' : 'Some game files could not be repaired.'), true)
        } else {
          notify((isAr ? rep.messageAr : rep.messageEn) || (isAr ? 'تم فحص وإصلاح ملفات اللعبة.' : 'Game files verified & repaired.'))
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysCheckEngine')?.addEventListener('click', async () => {
      try {
        const meta = await invoke<{ version?: string; buildId?: string; build_id?: string }>('engine_check_update')
        const ver = meta?.version ?? '—'
        const build = meta?.build_id ?? meta?.buildId ?? (isAr ? 'الأحدث' : 'latest')
        engineInfo = isAr
          ? `نسخة المحرك المتاحة: v${ver} (${build})`
          : `Latest verified engine: v${ver} (${build})`
        notify(isAr ? 'تم التحقق من إصدار المحرك.' : 'Engine version checked.')
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysEnsureEngine')?.addEventListener('click', async () => {
      if (engineBusy || busy) return
      engineBusy = true
      engineProgressMsg = ''
      engineProgressPct = 10
      render()
      try {
        const res = await invoke<EngineEnsureResult>('engine_ensure_installed', {
          config: ctx.config,
          forceUpdate: true,
        })
        if (res?.ready && res.exePath) {
          const boot = await invoke<{ config?: typeof ctx.config }>('bootstrap').catch(() => null)
          if (boot?.config) {
            ctx.setConfig(boot.config)
          } else {
            ctx.setConfig({
              ...ctx.config,
              paths: {
                ...ctx.config.paths,
                larpExe: res.exePath,
                cacheDir: res.cacheDir || ctx.config.paths.cacheDir,
              },
            })
            await ctx.saveConfig().catch(() => undefined)
          }
          const verTag = res.version ? ` v${res.version}` : ''
          engineInfo = isAr
            ? `تم تحديث وتوثيق المحرك${verTag} في ${res.exePath}`
            : `Engine${verTag} verified & updated at ${res.exePath}`
          notify(isAr ? `تم تحديث المحرك${verTag} بنجاح!` : `Engine${verTag} updated & verified!`)
        } else {
          notify(isAr ? 'تعذّر تحديث المحرك.' : 'Could not update engine.', true)
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        engineBusy = false
        engineProgressMsg = ''
        engineProgressPct = null
        if (!disposed) render()
      }
    })

    const runClassicSwitch = async () => {
      if (classicBusy || busy || disposed) return
      classicBusy = true
      classicProgress = null
      classicErrorHtml = null
      classicNotice = null
      render()
      try {
        const options: ClassicSwitchOptions = {
          restoreShortcuts: classicRestoreShortcuts,
          launchNow: true,
        }
        const res = await invoke<ClassicSwitchResult>('switch_to_classic_port', { options })
        const ver = bdi(res.sourceVersion || 'v0.8.0')
        const warnTail = res.warnings.length > 0 ? ` (${esc(res.warnings.join('; '))})` : ''
        classicNotice = isAr
          ? `تم تشغيل الإصدار الكلاسيكي (${ver}) بنجاح وحفظ نسخة احتياطية لتقدمك${warnTail}.`
          : `Classic (${ver}) launched and your progress was backed up${warnTail}.`
      } catch (e) {
        const raw = e instanceof Error ? e.message : String(e)
        const low = raw.toLowerCase()
        if (low.includes('asset_not_published')) {
          classicErrorHtml = tHtml('ovh.compat.compatNotPublished')
        } else if (
          low.includes('signature') ||
          low.includes('checksum') ||
          low.includes('sha256') ||
          low.includes('ed25519')
        ) {
          classicErrorHtml = tHtml('ovh.compat.compatVerifyError')
        } else {
          classicErrorHtml = esc(raw)
        }
      } finally {
        classicBusy = false
        classicProgress = null
        if (!disposed) render()
      }
    }

    const classicDialog = container.querySelector<HTMLDialogElement>('#sysClassicDialog')
    container.querySelector('#sysOpenClassicDialog')?.addEventListener('click', () => {
      if (classicBusy || busy) return
      if (classicDialog && typeof classicDialog.showModal === 'function') {
        classicDialog.returnValue = ''
        classicDialog.showModal()
      }
    })

    container.querySelector<HTMLInputElement>('#sysClassicShortcutsChk')?.addEventListener('change', (ev) => {
      classicRestoreShortcuts = (ev.currentTarget as HTMLInputElement).checked
    })

    classicDialog?.addEventListener('close', () => {
      const choice = classicDialog.returnValue
      classicDialog.returnValue = ''
      if (choice !== 'confirm' || classicBusy || disposed) return
      void runClassicSwitch()
    })

    container.querySelector('#sysClassicRetryBtn')?.addEventListener('click', () => {
      void runClassicSwitch()
    })

    container.querySelector('#sysClassicFallbackGuide')?.addEventListener('click', () => {
      void invoke('open_link', { name: 'rollback-guide' })
        .catch(() => invoke('open_external_url', { url: 'https://dukkangames.com/launcher-guide#rollback' }))
        .catch((e) => notify(String(e), true))
    })

    container.querySelector('#sysClassicFallbackReleases')?.addEventListener('click', () => {
      void invoke('open_link', { name: 'previous-port-releases' })
        .catch(() => invoke('open_external_url', { url: 'https://github.com/Lhbsh12/dukkangames-port/releases/latest' }))
        .catch((e) => notify(String(e), true))
    })

    container.querySelector('#sysCheckLauncherUpdate')?.addEventListener('click', async () => {
      launcherUpdateBusy = true
      render()
      try {
        launcherUpdate = await invoke<SetupSelfUpdateInfo>('check_setup_update')
        notify(
          launcherUpdate.updateAvailable
            ? (isAr ? `يتوفر تحديث للمشغّل: v${launcherUpdate.latestVersion}` : `Launcher update available: v${launcherUpdate.latestVersion}`)
            : (isAr ? `المشغّل محدّث (v${launcherUpdate.currentVersion}).` : `Launcher is up to date (v${launcherUpdate.currentVersion}).`),
        )
      } catch (e) {
        notify(String(e), true)
      } finally {
        launcherUpdateBusy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysInstallLauncherUpdate')?.addEventListener('click', async () => {
      if (!launcherUpdate?.updateAvailable || !launcherUpdate.verifiedSignature) return
      launcherUpdateBusy = true
      render()
      try {
        const didUpdate = await invoke<boolean>('install_setup_update')
        if (!didUpdate) {
          notify(isAr ? 'المشغّل محدّث بالفعل.' : 'Launcher is already up to date.')
        }
      } catch (e) {
        notify(String(e), true)
      } finally {
        launcherUpdateBusy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysCheckGameUpdate')?.addEventListener('click', async () => {
      if (!ctx.config.paths.gameDir) {
        notify(isAr ? 'حدد مجلد اللعبة أولاً.' : 'Set your game folder first.', true)
        return
      }
      busy = true
      render()
      try {
        gameUpdate = await invoke<GameUpdateStatus>('check_game_update', { gameDir: ctx.config.paths.gameDir })
        notify(
          gameUpdate.updateAvailable
            ? (isAr ? `يتوفر تحديث لبيانات اللعبة: ${gameUpdate.latestVersion}` : `Game data update available: ${gameUpdate.latestVersion}`)
            : (isAr ? 'بيانات اللعبة محدثة.' : 'Game data is up to date.'),
        )
      } catch (e) {
        notify(String(e), true)
      } finally {
        busy = false
        if (!disposed) render()
      }
    })

    container.querySelector('#sysLaunchSetupUpdater')?.addEventListener('click', async () => {
      if (!ctx.config.paths.gameDir) return
      try {
        const launched = await invoke<boolean>('launch_setup_updater', { gameDir: ctx.config.paths.gameDir })
        if (!launched) {
          await invoke('open_link', { name: 'guide' })
            .catch(() => invoke('open_link', { name: 'dukkan-support' }))
            .catch(() => invoke('open_external_url', { url: 'https://dukkangames.com/launcher-guide' }))
        }
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelectorAll<HTMLButtonElement>('[data-sys-theme]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        const preset = normalizeThemePreset(btn.dataset.sysTheme)
        const prev = ctx.config.theme
        const nextTheme = { ...ctx.config.theme, preset }
        ctx.setConfig({ ...ctx.config, theme: nextTheme })
        applyThemeToDocument(nextTheme)
        render()
        try {
          await ctx.saveConfig()
          notify(isAr ? `تم تفعيل المظهر: ${THEME_META[preset].ar}` : `Theme applied: ${THEME_META[preset].en}`)
        } catch (e) {
          ctx.setConfig({ ...ctx.config, theme: prev })
          applyThemeToDocument(prev)
          notify(String(e), true)
        }
      })
    })

    container.querySelector('#sysOpenWizard')?.addEventListener('click', () => void ctx.switchAppMode('wizard'))

    container.querySelector('#sysWhatsNew')?.addEventListener('click', () => {
      try {
        sessionStorage.setItem('dukkan.openWhatsNewOnce', '1')
      } catch {
        // ignore storage errors
      }
      ctx.switchView('play')
      window.dispatchEvent(new CustomEvent('dukkan:open-whats-new'))
    })

    container.querySelector('#sysBuildDiag')?.addEventListener('click', async () => {
      try {
        reportText = await invoke<string>('build_diagnostics', { config: ctx.config })
        notify(isAr ? 'تم إنشاء تقرير المساعدة الجاهز للإرسال.' : 'Help report ready to share with support.')
      } catch (e) {
        notify(String(e), true)
      }
    })

    container.querySelector('#sysSteamBtn')?.addEventListener('click', async () => {
      const nextEnabled = !steam?.added
      try {
        const res = await invoke<SteamShortcutResult>('steam_set_shortcut', { enabled: nextEnabled })
        if (!res?.ok) {
          notify(res?.message || (isAr ? 'تعذّر تحديث اختصار Steam.' : 'Could not update Steam shortcut.'), true)
        } else {
          steam = steam ? { ...steam, added: res.added, running: res.running } : { installed: true, running: res.running, added: res.added, steamPath: null, userCount: 1 }
          notify(res.added ? (res.running ? (isAr ? 'أُضيفت إلى Steam — أعد تشغيل Steam لتظهر.' : 'Added! Restart Steam to see GTA VI.') : (isAr ? 'تمت الإضافة إلى Steam.' : 'Added to Steam.')) : (isAr ? 'تمت الإزالة من Steam.' : 'Removed from Steam.'))
        }
      } catch (e) {
        notify(String(e), true)
      }
    })


    container.querySelector('#sysToggleLog')?.addEventListener('click', () => {
      logOpen = !logOpen
      if (logOpen) {
        void refreshLog()
      } else {
        render()
      }
    })

    container.querySelector('#sysRefreshLog')?.addEventListener('click', () => void refreshLog())
    container.querySelector('#sysCopyLog')?.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(logText)
        notify(isAr ? 'تم نسخ السجل.' : 'Log copied.')
      } catch (e) {
        notify(String(e), true)
      }
    })
  }

  render()
  void (async () => {
    const rtListener = await listen<RuntimeProgress>('runtime-progress', (ev) => {
      if (disposed) return
      rtProgress = ev.payload
      if (rtBusy) render()
    }).catch(() => null)
    if (disposed) {
      rtListener?.()
      return
    }
    unlistenRt = rtListener
    const engListener = await listen<{ stage?: string; bytes?: number; total?: number; message?: string }>('engine-install-progress', (ev) => {
      if (disposed || !ev.payload) return
      engineProgressMsg = ev.payload.message || ev.payload.stage || ''
      if (ev.payload.total && ev.payload.total > 0 && typeof ev.payload.bytes === 'number') {
        engineProgressPct = Math.min(100, Math.round((ev.payload.bytes / ev.payload.total) * 100))
      }
      if (engineBusy) render()
    }).catch(() => null)
    if (disposed) {
      engListener?.()
      return
    }
    unlistenEngine = engListener
    const compatListener = await listen<LegacyCompatProgress>('legacy-compat-progress', (ev) => {
      if (disposed || !ev.payload) return
      classicProgress = ev.payload
      if (!classicBusy) return
      const fillEl = container.querySelector<HTMLElement>('#sysClassicProgressFill')
      const msgEl = container.querySelector<HTMLElement>('#sysClassicProgressMsg')
      if (fillEl && msgEl) {
        const pct = typeof ev.payload.percent === 'number' && Number.isFinite(ev.payload.percent)
          ? Math.max(4, Math.min(100, ev.payload.percent))
          : 12
        fillEl.style.width = `${pct}%`
        msgEl.textContent = ev.payload.message || ev.payload.stage || ''
      } else {
        render()
      }
    }).catch(() => null)
    if (disposed) {
      compatListener?.()
      return
    }
    unlistenCompat = compatListener
    const [actRes, steamRes, rtRes, rbRes, compatRes] = await Promise.allSettled([
      invoke<ActivationStatus>('activation_status'),
      invoke<SteamStatus>('steam_status'),
      invoke<Package[]>('runtime_status', { larpExe: ctx.config.paths.larpExe }),
      invoke<PreviousPortRollbackStatus>('previous_port_rollback_status'),
      invoke<LegacyCompatStatus>('legacy_compat_v080_status'),
    ])
    if (disposed) return
    if (actRes.status === 'fulfilled') activation = actRes.value
    if (steamRes.status === 'fulfilled') steam = steamRes.value
    if (rtRes.status === 'fulfilled') runtimes = rtRes.value
    if (rbRes.status === 'fulfilled') rollbackStatus = rbRes.value
    if (compatRes.status === 'fulfilled') compatStatus = compatRes.value
    render()
  })()

  return () => {
    disposed = true
    if (unlistenRt) {
      unlistenRt()
      unlistenRt = null
    }
    if (unlistenEngine) {
      unlistenEngine()
      unlistenEngine = null
    }
    if (unlistenCompat) {
      unlistenCompat()
      unlistenCompat = null
    }
  }
}
