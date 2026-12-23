import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { open, save } from '@tauri-apps/plugin-dialog'
import { getLang, tHtml } from '../i18n/index'
import { applyThemeToDocument, normalizeThemePreset, SUPPORTED_THEME_PRESETS, type ThemePresetId } from '../palette'
import type { SetupSelfUpdateInfo } from '../update-ui'
import type {
  ActivationStatus,
  BatchFixReport,
  EngineEnsureResult,
  GameUpdateStatus,
  LegacyCompatProgress,
  LegacyCompatResult,
  LegacyCompatStatus,
  Package,
  PreviousPortRollbackStatus,
  RollbackResult,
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
  let rollbackBusy = false
  let rollbackRestoreShortcuts = true
  let compatStatus: LegacyCompatStatus | null = null
  let compatBusy = false
  let compatError: string | null = null
  let compatNotice: string | null = null
  let compatProgress: LegacyCompatProgress | null = null
  let compatDrawerOpen = false
  let unlistenCompat: UnlistenFn | null = null
  let launcherUpdate: SetupSelfUpdateInfo | null = null
  let launcherUpdateBusy = false
  let gameUpdate: GameUpdateStatus | null = null

  const rollbackUnavailableText = (rb: PreviousPortRollbackStatus | null, isAr: boolean): string => {
    switch (rb?.reasonCode) {
      case 'engine_missing':
        return isAr
          ? `تم العثور على ${bdi('DukkanGamesPort.exe')} السابق لكن ملف المحرك المرافق ${bdi('DukkanGamesEngine.exe')} مفقود. يمكنك نسخ الحفظ وتنزيل الإصدار السابق بأمان من الروابط أدناه.`
          : `Previous ${bdi('DukkanGamesPort.exe')} was found, but its companion ${bdi('DukkanGamesEngine.exe')} is missing. Back up your saves and download a clean previous release below.`
      case 'engine_v3_mixed':
        return isAr
          ? `ملف المحرك الموجود بجانب ${bdi('DukkanGamesPort.exe')} يتبع لإصدار v3 (${bdi('cache-v08')}). لتجنب تعارض الإصدارات، انسخ الحفظ ونزّل إصداراً سابقاً نظيفاً من الروابط أدناه.`
          : `The companion engine beside ${bdi('DukkanGamesPort.exe')} belongs to v3 (${bdi('cache-v08')}). Back up your saves and download a clean previous release below to avoid mixing versions.`
      default:
        return isAr
          ? 'لم يتم العثور على مجلد الإصدار السابق على القرص — هذا طبيعي في التثبيت الجديد. يمكنك دائماً نسخ الحفظ أو تنزيل الإصدار السابق من الروابط أدناه.'
          : 'No previous DukkanGamesPort.exe install was detected on disk (normal for fresh v3 installs). You can always back up saves or download a previous release below.'
    }
  }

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
              <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysWhatsNew">${isAr ? `ما الجديد في ${bdi('v3.1.0')}` : "What's New in v3.1.0"}</button>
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

        <!-- 6. Safe 1-Click Rollback to Previous Port -->
        <section class="vc-card is-wide">
          <div class="vc-card-head">
            <div>
              <h2 class="vc-card-title">${isAr ? `الرجوع الآمن للإصدار السابق (${bdi('v0.8.x / v0.9.x')})` : 'Safe 1-Click Rollback to Previous Port (v0.8.x / v0.9.x)'}</h2>
              <p class="vc-card-sub">${isAr ? `عُد إلى مشغّل البورت السابق بضغطة واحدة مع نسخة احتياطية تلقائية لتقدمك، ودون حذف ملفات الحفظ أو اللعبة أو كاش ${bdi('v3')}.` : 'Switch back to your intact previous DukkanGamesPort.exe anytime — automatically backs up newer saves and keeps Game Files & v3 cache untouched.'}</p>
            </div>
            <span class="vc-badge ${rollbackStatus?.available ? 'vc-badge-ok' : 'vc-badge-muted'}">${rollbackStatus === null ? (isAr ? 'جارٍ الفحص…' : 'Checking…') : rollbackStatus.available ? (isAr ? 'جاهز للرجوع' : 'Ready') : (isAr ? 'دليل يدوي' : 'Manual Fallback')}</span>
          </div>
          ${
            rollbackStatus?.available
              ? `<div class="vc-stack" style="gap:6px;">
                  <div class="vc-banner is-ok" style="font-size:12px;">
                    <div><strong>${isAr ? 'تم العثور على الإصدار السابق سليماً:' : 'Intact previous port found:'}</strong> ${bdi(rollbackStatus.portDir ?? '')}${rollbackStatus.sourceVersion ? ` · ${bdi(rollbackStatus.sourceVersion)}` : ''}</div>
                    <div style="opacity:0.9;margin-top:2px;">${
                      rollbackStatus.hasLegacyCache
                        ? (isAr
                            ? `كاش المظللات القديم (${bdi(rollbackStatus.legacyCacheName ?? 'cache')}) محفوظ وجاهز دون إعادة تجميع · سيتم نسخ تقدمك الحالي احتياطياً في ملف ${bdi('.zip')} قبل الرجوع.`
                            : `Warm legacy shader cache (${bdi(rollbackStatus.legacyCacheName ?? 'cache')}) is intact · current saves will be backed up to a .zip automatically before switching.`)
                        : (isAr
                            ? `سيتم نسخ تقدمك الحالي احتياطياً في ملف ${bdi('.zip')} والحفاظ على أحدث ملفات الحفظ عند فتح البورت السابق.`
                            : 'Current saves will be backed up to a .zip and newest progress stays preserved when launching the previous port.')
                    }</div>
                  </div>
                  <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
                    <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysOpenRollbackDialog" ${busy || rollbackBusy ? 'disabled' : ''}>${rollbackBusy ? (isAr ? 'جارٍ الرجوع…' : 'Switching Back…') : (isAr ? 'الرجوع إلى الإصدار السابق' : 'Switch Back to Previous Port')}</button>
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" data-open-folder="previous-port">${isAr ? 'فتح مجلد الإصدار السابق' : 'Open Previous Port Folder'}</button>
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysOpenRollbackGuide">${isAr ? 'دليل الرجوع ↗' : 'Rollback Guide ↗'}</button>
                  </div>
                </div>`
              : `<div class="vc-stack" style="gap:6px;">
                  <p class="vc-card-sub" style="margin:0;">${rollbackUnavailableText(rollbackStatus, isAr)}</p>
                  <div class="vc-row" style="gap:6px;flex-wrap:wrap;">
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysRollbackBackupSaves" ${busy ? 'disabled' : ''}>${isAr ? 'نسخ الحفظ (.zip)' : 'Backup Saves (.zip)'}</button>
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysOpenPrevReleases">${isAr ? 'تنزيل الإصدار السابق ↗' : 'Previous Port Releases ↗'}</button>
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysOpenRollbackGuide">${isAr ? 'دليل الرجوع ↗' : 'Rollback Guide ↗'}</button>
                  </div>
                </div>`
          }
          <details class="v31-compat-drawer" id="sysCompatDrawer" ${compatDrawerOpen ? 'open' : ''}>
            <summary>${tHtml('ovh.compat.compatSummary')}</summary>
            <div class="v31-compat-body">
              <p class="v31-compat-desc">${tHtml('ovh.compat.compatDesc')}</p>
              <div class="v31-compat-warns">
                <div class="v31-compat-warn">${tHtml('ovh.compat.compatSpaceWarn')} <span class="v31-compat-meta">${bdi(`~${(compatStatus?.approxCacheGb || '3.5–4 GB').replace(/\s*GB$/i, '')} GB cache-v06 + ~650 MB runtime`)}</span></div>
                <div class="v31-compat-warn">${tHtml('ovh.compat.compatSettingsWarn')} <span class="v31-compat-meta">${isAr ? `(${bdi('settings.ini')} مقابل ${bdi('lmb.toml')} · ملفات الحفظ و${bdi('bindings.ini')} تبقى مشتركة ومحمية)` : `(${bdi('settings.ini')} vs ${bdi('lmb.toml')} · saves & ${bdi('bindings.ini')} kept shared & protected)`}</span></div>
              </div>
              <div class="vc-row" style="gap:6px;flex-wrap:wrap;align-items:center;">
                ${
                  compatStatus?.installed
                    ? `<span class="vc-badge vc-badge-ok">${tHtml('ovh.compat.compatInstalled')}${compatStatus.tag ? ` · ${bdi(compatStatus.tag)}` : ''}</span>
                       <button type="button" class="vc-btn vc-btn-primary vc-btn-sm" id="sysCompatLaunchBtn" ${busy || compatBusy ? 'disabled' : ''}>${tHtml('ovh.compat.compatLaunchBtn')}</button>`
                    : `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="sysCompatDownloadBtn" ${busy || compatBusy ? 'disabled' : ''}>${compatBusy ? tHtml('ovh.compat.compatDownloading') : `${tHtml('ovh.compat.compatDownloadBtn')} (${bdi('Ed25519')})`}</button>`
                }
              </div>
              ${
                compatBusy
                  ? `<div class="v31-compat-progress" id="sysCompatProgress">
                      <div class="vc-progress-track">
                        <div class="vc-progress-fill" id="sysCompatProgressFill" style="width:${Math.max(4, Math.min(100, compatProgress?.percent ?? 12))}%;"></div>
                      </div>
                      <p class="v31-compat-progress-msg" id="sysCompatProgressMsg">${esc(compatProgress?.message || compatProgress?.stage || (isAr ? 'جارٍ التنزيل…' : 'Downloading…'))}</p>
                    </div>`
                  : ''
              }
              ${compatNotice ? `<div class="vc-banner is-ok v31-compat-msg">${compatNotice}</div>` : ''}
              ${compatError ? `<div class="vc-banner is-warn v31-compat-msg">${compatError}</div>` : ''}
            </div>
          </details>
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
      <dialog id="sysRollbackDialog" class="vc-confirm-dialog" dir="${isAr ? 'rtl' : 'ltr'}" aria-labelledby="sysRollbackDialogTitle">
        <h1 id="sysRollbackDialogTitle">${isAr ? 'تأكيد الرجوع إلى الإصدار السابق' : 'Confirm Rollback to Previous Port'}</h1>
        <ul class="vc-confirm-dialog-list">
          <li>${isAr ? `سيتم حفظ نسخة احتياطية فورية من ملفات الحفظ في ملف ${bdi('.zip')} وضمان عدم استبدال تقدمك الأحدث.` : 'Your latest saves are backed up automatically to a timestamped .zip and kept active (newer progress is never masked).'}</li>
          <li>${isAr ? `لن يتم حذف ${bdi('Game Files')} أو ${bdi('SavesVault')} أو ${bdi('bindings.ini')} أو كاش ${bdi('cache-v08')} — يمكنك العودة لـ ${bdi('v3')} في أي وقت.` : 'Game Files, SavesVault, bindings.ini, and cache-v08 stay 100% untouched — you can return to v3 anytime.'}</li>
          <li>${isAr ? `سيتم تشغيل ${bdi(rollbackStatus?.portExe ?? 'DukkanGamesPort.exe')} وإغلاق مشغّل ${bdi('v3')}.` : `Launches ${bdi(rollbackStatus?.portExe ?? 'DukkanGamesPort.exe')} cleanly and closes Launcher v3.`}</li>
        </ul>
        <label class="vc-confirm-dialog-check">
          <input type="checkbox" id="sysRollbackShortcutsChk" ${rollbackRestoreShortcuts ? 'checked' : ''} />
          <span>${isAr ? `إعادة توجيه اختصارات سطح المكتب وقائمة ابدأ إلى ${bdi('DukkanGamesPort.exe')} (لن يحذفها إلغاء تثبيت ${bdi('v3')} لاحقاً)` : 'Restore Desktop & Start Menu shortcuts to DukkanGamesPort.exe (safe even if you later uninstall v3)'}</span>
        </label>
        <form method="dialog" class="vc-confirm-dialog-actions">
          <button type="submit" value="cancel" class="vc-btn vc-btn-ghost vc-btn-sm" autofocus>${isAr ? 'إلغاء' : 'Cancel'}</button>
          <button type="submit" value="confirm" class="vc-btn vc-btn-primary vc-btn-sm">${isAr ? 'نعم، ارجع وشغّل الإصدار السابق' : 'Yes, Roll Back & Launch'}</button>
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

    const rollbackDialog = container.querySelector<HTMLDialogElement>('#sysRollbackDialog')
    container.querySelector('#sysOpenRollbackDialog')?.addEventListener('click', () => {
      if (!rollbackStatus?.available || rollbackBusy || busy) return
      if (rollbackDialog && typeof rollbackDialog.showModal === 'function') {
        rollbackDialog.returnValue = ''
        rollbackDialog.showModal()
      }
    })

    container.querySelector<HTMLInputElement>('#sysRollbackShortcutsChk')?.addEventListener('change', (ev) => {
      rollbackRestoreShortcuts = (ev.currentTarget as HTMLInputElement).checked
    })

    rollbackDialog?.addEventListener('close', () => {
      const choice = rollbackDialog.returnValue
      rollbackDialog.returnValue = ''
      if (choice !== 'confirm' || rollbackBusy || disposed) return
      void (async () => {
        rollbackBusy = true
        render()
        try {
          const res = await invoke<RollbackResult>('rollback_to_previous_port', {
            options: {
              restoreShortcuts: rollbackRestoreShortcuts,
              launchNow: true,
            },
          })
          const warnTail = res.warnings.length > 0 ? ` (${res.warnings.join('; ')})` : ''
          notify(
            isAr
              ? `تم تشغيل الإصدار السابق بنجاح وحفظ نسخة احتياطية للحفظ${warnTail}.`
              : `Previous port launched and saves backed up${warnTail}.`,
          )
        } catch (e) {
          notify(String(e), true)
        } finally {
          rollbackBusy = false
          if (!disposed) render()
        }
      })()
    })

    container.querySelector('#sysRollbackBackupSaves')?.addEventListener('click', () => {
      container.querySelector<HTMLButtonElement>('#sysBackupSaves')?.click()
    })

    container.querySelector('#sysOpenRollbackGuide')?.addEventListener('click', () => {
      void invoke('open_link', { name: 'rollback-guide' })
        .catch(() => invoke('open_external_url', { url: 'https://dukkangames.com/launcher-guide#rollback' }))
        .catch((e) => notify(String(e), true))
    })

    container.querySelector('#sysOpenPrevReleases')?.addEventListener('click', () => {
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

    const compatDrawerEl = container.querySelector<HTMLDetailsElement>('#sysCompatDrawer')
    compatDrawerEl?.addEventListener('toggle', () => {
      compatDrawerOpen = compatDrawerEl.open
    })

    container.querySelector('#sysCompatDownloadBtn')?.addEventListener('click', async () => {
      if (compatBusy || disposed) return
      compatBusy = true
      compatDrawerOpen = true
      compatProgress = null
      compatError = null
      compatNotice = null
      render()
      try {
        const res = await invoke<LegacyCompatResult>('download_legacy_compat_v080')
        compatStatus = {
          installed: Boolean(res?.ok),
          installDir: res?.installDir ?? null,
          exePath: res?.exePath ?? null,
          tag: res?.tag ?? 'v0.8.0',
          repo: res?.repo ?? '',
          approxCacheGb: compatStatus?.approxCacheGb ?? '3.5–4 GB',
        }
        compatNotice = `${tHtml('ovh.compat.compatInstalled')}${res?.tag ? ` (${bdi(res.tag)})` : ''}${res?.bindingsPreserved ? (isAr ? ` · تم الحفاظ على ${bdi('bindings.ini')}` : ` · ${bdi('bindings.ini')} preserved`) : ''}`
      } catch (e) {
        const raw = String(e)
        const lower = raw.toLowerCase()
        if (lower.includes('asset_not_published')) {
          compatNotice = tHtml('ovh.compat.compatNotPublished')
        } else if (
          lower.includes('verify') ||
          lower.includes('signature') ||
          lower.includes('ed25519') ||
          lower.includes('hash') ||
          lower.includes('checksum') ||
          lower.includes('sha256')
        ) {
          compatError = `${tHtml('ovh.compat.compatVerifyError')} ${bdi(raw)}`
        } else {
          compatError = esc(raw)
        }
      } finally {
        compatBusy = false
        compatProgress = null
        if (!disposed) render()
      }
    })

    container.querySelector('#sysCompatLaunchBtn')?.addEventListener('click', async () => {
      if (compatBusy || disposed) return
      compatBusy = true
      compatError = null
      compatNotice = null
      render()
      try {
        await invoke<boolean>('launch_legacy_compat_v080')
        const tag = compatStatus?.tag || 'v0.8.0-dukkangames.7'
        compatNotice = isAr
          ? `تم تشغيل إصدار التوافق ${bdi(tag)}.`
          : `Launched compatibility build ${bdi(tag)}.`
      } catch (e) {
        const raw = String(e)
        const lower = raw.toLowerCase()
        if (lower.includes('asset_not_published')) {
          compatNotice = tHtml('ovh.compat.compatNotPublished')
        } else {
          compatError = esc(raw)
        }
      } finally {
        compatBusy = false
        if (!disposed) render()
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
      compatProgress = ev.payload
      if (!compatBusy) return
      const fillEl = container.querySelector<HTMLElement>('#sysCompatProgressFill')
      const msgEl = container.querySelector<HTMLElement>('#sysCompatProgressMsg')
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
