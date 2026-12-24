import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { open } from '@tauri-apps/plugin-dialog'
import heroUrl from '../assets/gta-vi-hero.webp'
import logoUrl from '../assets/logo.png'
import { getLang, setLang, tHtml, tText } from '../i18n/index'
import type {
  ActivationStatus,
  ArabicFont,
  ArabicModStatus,
  ArabicMode,
  BatchFixReport,
  DownloadOutcome,
  DownloadProgress,
  DriveInfo,
  EngineEnsureResult,
  ExistingFolderResult,
  Hardware,
  InputMode,
  LmbPresetDto,
  LmbPresetId,
  LmbStateDto,
  ManifestPreview,
  Package,
  PortActivationResult,
  PreflightReport,
  RuntimeProgress,
  SetupCheck,
  ShellViewContext,
  SteamStatus,
  VcppInstallResult,
  VerifyRepairReport,
} from '../types'

const MANIFEST_URL = 'https://cdn.dukkangames.com/data/data-manifest.json'
const BUY_CODE_URL = 'https://dukkangames.com/gta-vi'
const FALLBACK_REQUIRED_BYTES = 250 * 1024 ** 3

const esc = (v: string): string =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

const bdi = (v: string): string => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`

const formatBidiTokens = (v: string): string =>
  esc(v).replace(
    /([A-Za-z0-9][A-Za-z0-9+.\-:_/\\()%]*(?:[ \t]+[A-Za-z0-9+.\-:_/\\()%]+)*)/g,
    (match) => {
      const trimmed = match.trim()
      if (!/[A-Za-z%\\]/.test(trimmed)) return match
      return `<bdi dir="ltr" class="ltr-isolate">${trimmed}</bdi>`
    },
  )

const fmtSize = (bytes: number): string => {
  const safe = Math.max(0, bytes)
  if (safe >= 1024 ** 4) return `${(safe / 1024 ** 4).toFixed(1)} TB`
  return `${(safe / 1024 ** 3).toFixed(1)} GB`
}

const fmtEta = (sec: number | null | undefined, isAr: boolean): string => {
  if (!sec || !Number.isFinite(sec) || sec <= 0) return ''
  const mins = Math.floor(sec / 60)
  const rem = Math.floor(sec % 60)
  if (mins >= 60) return isAr ? `${Math.floor(mins / 60)}س ${mins % 60}د` : `${Math.floor(mins / 60)}h ${mins % 60}m`
  if (mins > 0) return isAr ? `${mins}د ${rem}ث` : `${mins}m ${rem}s`
  return isAr ? `${rem}ث` : `${rem}s`
}

const ICON_MIN = `<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><path d="M2 6h8"/></svg>`
const ICON_CLOSE = `<svg viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.3" aria-hidden="true"><path d="M2.5 2.5l7 7M9.5 2.5l-7 7"/></svg>`
const ICON_ARROW_RIGHT = `<svg class="vc-icon-flip-rtl" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 12h14M13 6l6 6-6 6"/></svg>`
const ICON_ARROW_LEFT = `<svg class="vc-icon-flip-rtl" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M19 12H5M11 6l-6 6 6 6"/></svg>`
const ICON_PLAY = `<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5.5v13l11-6.5z"/></svg>`
const ICON_AUDIO_ON = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>`
const ICON_AUDIO_OFF = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="23" y1="9" x2="17" y2="15"/><line x1="17" y1="9" x2="23" y2="15"/></svg>`
const GUIDE_URL = 'https://dukkangames.com/launcher-guide'

const TIERS: Array<{ id: Exclude<LmbPresetId, 'custom'>; en: string; ar: string; descEn: string; descAr: string; memTag?: string }> = [
  { id: 'ultra_low_6gb', en: 'Ultra-Low', ar: 'منخفض جداً', memTag: '6 GB', descEn: '6 GB · 40 FPS · No FG · 1080p — Balanced DLSS Preset M, 50% crowd/traffic for smooth CPU pacing, safe 2880 MB streaming.', descAr: '6 GB · 40 FPS · بدون FG · 1080p — DLSS متوازن (Preset M) مع كثافة 50% لسلاسة المعالج وتدفق آمن 2880 MB.' },
  { id: 'low_spec_8gb', en: 'Low-Spec', ar: 'مواصفات اقتصادية', memTag: '8 GB', descEn: '8 GB · 40 FPS · No FG · 1080p — Quality DLSS Preset M, full textures, 50% crowd/traffic, safe 3600 MB streaming.', descAr: '8 GB · 40 FPS · بدون FG · 1080p — DLSS عالي الجودة (Preset M) وقوام كامل وكثافة 50% وتدفق آمن 3600 MB.' },
  { id: 'series_s', en: 'Xbox Series S', ar: 'Xbox Series S', descEn: 'Balanced · 1080p · Smart Detail', descAr: 'متوازن · 1080p · تفاصيل ذكية' },
  { id: 'series_x', en: 'Xbox Series X', ar: 'Xbox Series X', descEn: 'Quality · Crisp Reflections & World', descAr: 'جودة عالية · انعكاسات وعالم واضح' },
  { id: 'ps5_pro', en: 'PS5 Pro', ar: 'PS5 Pro', descEn: 'Ultra High · Enhanced RT & Clarity', descAr: 'جودة فائقة · تتبع أشعة ووضوح أعلى' },
  { id: 'high_end_pc', en: 'High-End PC', ar: 'حاسوب فائق', descEn: 'Maximum Fidelity · >= 16 GB VRAM', descAr: 'أقصى جودة رسومية · >= 16 GB VRAM' },
]

const VALID_TIER_IDS = new Set<string>(TIERS.map((t) => t.id))

const normalizeTierId = (raw?: string | null): Exclude<LmbPresetId, 'custom'> | null => {
  const norm = (raw ?? '').trim().toLowerCase()
  if (VALID_TIER_IDS.has(norm)) return norm as Exclude<LmbPresetId, 'custom'>
  return null
}

export interface UpgraderPrefsSummaryLike {
  saveFileCount: number
  hasBindingsIni: boolean
  bindingsPath?: string | null
  rollback?: { available?: boolean; sourceVersion?: string | null; portDir?: string | null; portExe?: string | null; [k: string]: unknown }
  gpuVramGib: number | null
  recommendedPresetId: string
  prefsWizardVersion: number
  currentPrefsWizardVersion: number
  needsPrefsSheet: boolean
}

type LmbPresetWithVram = LmbPresetDto & {
  minVramGb?: number
  recommendedVramGb?: number
  tierId?: string
}

const FALLBACK_RECOMMENDED_VRAM_GB: Record<Exclude<LmbPresetId, 'custom'>, number> = {
  ultra_low_6gb: 6,
  low_spec_8gb: 8,
  series_s: 8,
  series_x: 12,
  ps5_pro: 12,
  high_end_pc: 16,
  exp_crisp_rt: 8,
  exp_ray_recon: 10,
}

const resolvePresetRecommendedVram = (
  tierId: string,
  presets: LmbPresetWithVram[],
): number | null => {
  const dto = presets.find((p) => p.id === tierId || p.tierId === tierId)
  if (dto && typeof dto.recommendedVramGb === 'number' && Number.isFinite(dto.recommendedVramGb) && dto.recommendedVramGb > 0) {
    return dto.recommendedVramGb
  }
  const norm = normalizeTierId(tierId)
  return norm ? FALLBACK_RECOMMENDED_VRAM_GB[norm] : null
}

let savedWizardStep: number | null = null
let savedStepFallbackWarn = false

export function mountWizardView(container: HTMLElement, ctx: ShellViewContext): () => void {
  let disposed = false
  let step = savedWizardStep ?? 1
  let existingGameDetected = Boolean(ctx.launchModeInfo?.existingGameDetected)
  let activationValid = Boolean(ctx.launchModeInfo?.hasValidReceipt)
  let showAltCodeInput = !activationValid
  let pcCheckDone = false
  let codeDraft = ''
  let statusMsg = ''
  let statusKind: 'info' | 'ok' | 'warn' | 'err' = 'info'
  let busy = false

  let drives: DriveInfo[] = []
  let selectedRoot = ''
  let targetGameDir = ctx.config.paths.gameDir || ''
  let targetEngineDir = ''
  let targetCacheDir = ''
  let manifestTotalBytes = FALLBACK_REQUIRED_BYTES
  let preflight: PreflightReport | null = null
  let existingFolderWarning = ''
  let verifiedExistingOnHdd = false

  let dlProgress: DownloadProgress | null = null
  let dlRunning = false
  let dlPausePending = false
  let dlDone = existingGameDetected
  let redlConfirmStep: 0 | 1 | 2 = 0
  let pendingNavStep: number | null = null
  let showPauseBackConfirm = false
  let runtimeStatusMsg = ''

  let langConfirmed = step > 1
  let langSwitching = false
  let gameLangMode: ArabicMode = ctx.config.arabicMode ?? 'off'
  let arabicFont: ArabicFont = ctx.config.arabicFont ?? 'ibm_plex'
  const rawInitInput = ctx.config.launch.inputMode
  let inputMode: InputMode =
    rawInitInput === 'playstation' || rawInitInput === 'xbox' || rawInitInput === 'mnk'
      ? rawInitInput
      : 'mnk'

  let hw: Hardware | null = null
  let lmbPresets: LmbPresetWithVram[] = []
  let existingLmb = false
  let lmbMismatchHint = false
  let lmbHighStreamBudget = false
  let optOptimize = true
  let recommendedTier: Exclude<LmbPresetId, 'custom'> = 'low_spec_8gb'
  let selectedTier: Exclude<LmbPresetId, 'custom'> = 'low_spec_8gb'
  let hasBindingsIni = false
  let optSteam = false
  let steam: SteamStatus = { installed: false, running: false, added: false, steamPath: null, userCount: 0 }
  let runtimes: Package[] = []
  let prepBusy = false
  let prepMsg = ''
  let prepPct: number | null = null
  let prepDone = false
  let prepError = false

  let unlistenProgress: UnlistenFn | null = null
  let unlistenRt: UnlistenFn | null = null
  let unlistenEngine: UnlistenFn | null = null

  const canVisitStep = (n: number): boolean => {
    if (n === 1) return true
    if (n === 2) return true
    if (n === 3) {
      return (
        Boolean(targetGameDir) &&
        (Boolean(preflight?.canProceed) || existingGameDetected || verifiedExistingOnHdd)
      )
    }
    if (n === 4) {
      return (
        activationValid &&
        Boolean(targetGameDir) &&
        (Boolean(preflight?.canProceed) || existingGameDetected || verifiedExistingOnHdd)
      )
    }
    if (n === 5) return activationValid && (dlDone || existingGameDetected)
    return false
  }

  const getWin = () => {
    try {
      return getCurrentWindow()
    } catch {
      return null
    }
  }

  const deriveDriveKind = (d: DriveInfo): 'ssd' | 'hdd' | 'unknown' => {
    const raw = (d.driveKind ?? '').trim().toLowerCase()
    if (raw === 'ssd' || raw === 'hdd' || raw === 'unknown') return raw
    return d.isSsd ? 'ssd' : 'unknown'
  }

  const matchSelectedRootFromDir = (dir: string) => {
    if (!dir || drives.length === 0) return
    const lower = dir.toLowerCase()
    const match = drives.find((d) => lower.startsWith((d.rootPath || d.letter).toLowerCase()))
    if (match) selectedRoot = match.rootPath || match.letter
  }

  const patchDlProgressInPlace = () => {
    if (step !== 4) return
    const isAr = getLang() === 'ar'
    const pct =
      dlProgress && dlProgress.totalBytes > 0
        ? Math.min(100, Math.round((dlProgress.bytesDone / dlProgress.totalBytes) * 100))
        : dlDone
          ? 100
          : 0
    const mbps = dlProgress && dlProgress.speedBps > 0 ? `${(dlProgress.speedBps / (1024 * 1024)).toFixed(1)} MB/s` : '—'
    const pctEl = container.querySelector<HTMLElement>('#wizDlPct')
    if (pctEl) pctEl.innerHTML = bdi(`${pct}%`)
    const bytesEl = container.querySelector<HTMLElement>('#wizDlBytes')
    if (bytesEl) {
      bytesEl.innerHTML = dlProgress ? bdi(`${fmtSize(dlProgress.bytesDone)} / ${fmtSize(dlProgress.totalBytes)}`) : bdi('0.0 GB')
    }
    const speedEl = container.querySelector<HTMLElement>('#wizDlSpeed')
    if (speedEl) speedEl.innerHTML = bdi(mbps)
    const etaEl = container.querySelector<HTMLElement>('#wizDlEta')
    if (etaEl) etaEl.textContent = fmtEta(dlProgress?.etaSeconds, isAr)
    const fillEl = container.querySelector<HTMLElement>('#wizDlFill')
    if (fillEl) fillEl.style.width = `${pct}%`
    const fileEl = container.querySelector<HTMLElement>('#wizDlFile')
    if (fileEl) {
      fileEl.textContent = dlProgress?.currentFile
        ? dlProgress.currentFile
        : dlDone
          ? isAr ? 'اكتمل التحميل والتجهيز!' : 'Download & runtime setup complete!'
          : isAr ? 'اضغط بدء التحميل للمتابعة.' : 'Press Start Download to begin.'
    }
  }

  const patchPrepInPlace = () => {
    if (step !== 5) return
    const msgEl = container.querySelector<HTMLElement>('#wizPrepMsg')
    if (msgEl) {
      msgEl.textContent = prepMsg
      msgEl.style.color = prepDone ? '#a7f3d0' : prepError ? '#fca5a5' : '#bae6fd'
    }
    const fillEl = container.querySelector<HTMLElement>('#wizPrepFill')
    if (fillEl) fillEl.style.width = `${prepPct ?? 35}%`
  }

  const refreshPreflight = async (dir: string) => {
    if (!dir) return
    try {
      preflight = await invoke<PreflightReport>('run_preflight', {
        targetDir: dir,
        manifestUrl: MANIFEST_URL,
        fallbackTotalBytes: manifestTotalBytes,
      })
      pcCheckDone = Boolean(preflight?.canProceed || existingGameDetected || verifiedExistingOnHdd)
    } catch (err) {
      preflight = null
      pcCheckDone = existingGameDetected || verifiedExistingOnHdd
      statusKind = 'err'
      statusMsg = getLang() === 'ar' ? `تعذّر فحص القرص: ${String(err)}` : `Could not check drive: ${String(err)}`
    }
    if (!disposed) render()
  }

  const commitTargetGameDir = async (dir = targetGameDir): Promise<void> => {
    if (!dir) return
    targetGameDir = dir
    if (ctx.config.paths.gameDir !== dir) {
      ctx.setConfig({ ...ctx.config, paths: { ...ctx.config.paths, gameDir: dir } })
    }
    await ctx.saveConfig().catch(() => undefined)
  }

  const selectDriveRoot = async (rootPath: string) => {
    selectedRoot = rootPath
    preflight = null
    pcCheckDone = existingGameDetected
    existingFolderWarning = ''
    verifiedExistingOnHdd = false
    statusMsg = ''
    try {
      const layout = await invoke<{ gameDir?: string; engineDir?: string; cacheDir?: string }>('derive_target_layout', { selectedPath: rootPath })
      if (layout?.gameDir) {
        targetGameDir = layout.gameDir
        targetEngineDir = layout.engineDir ?? ''
        targetCacheDir = layout.cacheDir ?? ''
      }
    } catch {
      targetGameDir = rootPath
      targetEngineDir = ''
      targetCacheDir = ''
    }
    render()
    void refreshPreflight(targetGameDir)
  }

  const verifyExistingFolderAtTarget = async () => {
    if (!targetGameDir || busy) return
    const isAr = getLang() === 'ar'
    busy = true
    statusMsg = ''
    render()
    try {
      const res = await invoke<ExistingFolderResult>('verify_existing_folder', {
        targetDir: targetGameDir,
        manifestUrl: MANIFEST_URL,
      })
      if (res.cancelled) {
        statusKind = 'info'
        statusMsg = isAr ? 'تم إلغاء الفحص.' : 'Verification cancelled.'
      } else if (res.ok) {
        existingGameDetected = true
        dlDone = true
        pcCheckDone = true
        verifiedExistingOnHdd = res.driveKind === 'hdd'
        const verifiedDir = res.path || targetGameDir
        if (verifiedDir && verifiedDir !== targetGameDir) {
          const layout = await invoke<{ engineDir?: string; cacheDir?: string }>('derive_target_layout', {
            selectedPath: verifiedDir,
          }).catch(() => null)
          targetEngineDir = layout?.engineDir ?? targetEngineDir
          targetCacheDir = layout?.cacheDir ?? targetCacheDir
        }
        await commitTargetGameDir(verifiedDir)
        existingFolderWarning = (isAr ? res.warningAr : res.warningEn) || ''
        statusKind = existingFolderWarning ? 'warn' : 'ok'
        statusMsg = existingFolderWarning || (isAr ? res.messageAr : res.messageEn)
      } else {
        existingFolderWarning = (isAr ? res.warningAr : res.warningEn) || ''
        statusKind = 'err'
        statusMsg = isAr ? res.messageAr : res.messageEn
      }
    } catch (err) {
      statusKind = 'err'
      statusMsg = String(err)
    } finally {
      busy = false
      if (!disposed) render()
    }
  }

  const prepareEverything = async (): Promise<boolean> => {
    if (prepBusy || disposed) return false
    prepBusy = true
    prepDone = false
    prepError = false
    prepPct = 10
    const isAr = getLang() === 'ar'
    try {
      // 1. Ensure verified v3-compatible DukkanGamesEngine.exe is installed first.
      prepMsg = isAr ? 'جارٍ التحقق من محرك اللعبة…' : 'Checking game engine…'
      render()
      const eng = await invoke<EngineEnsureResult>('engine_ensure_installed', { config: ctx.config })
      if (!eng?.ready || !eng.exePath) {
        throw new Error(
          isAr ? 'تعذّر تجهيز محرك اللعبة المعتمد.' : 'Could not verify or install the game engine.',
        )
      }
      const nextCacheDir = eng.cacheDir || ctx.config.paths.cacheDir
      if (eng.exePath !== ctx.config.paths.larpExe || nextCacheDir !== ctx.config.paths.cacheDir) {
        ctx.setConfig({
          ...ctx.config,
          paths: { ...ctx.config.paths, larpExe: eng.exePath, cacheDir: nextCacheDir },
        })
        await ctx.saveConfig().catch(() => undefined)
      }

      // 2. Download & verify ALL required runtimes.
      runtimes = await invoke<Package[]>('runtime_status', { larpExe: ctx.config.paths.larpExe })
      const missingRt = runtimes.filter((r) => !r.optional && r.status !== 'Verified')
      if (missingRt.length > 0) {
        prepMsg = isAr
          ? `جارٍ تحميل ${missingRt.length} حزم تشغيل ورسوميات أساسية…`
          : `Downloading ${missingRt.length} required runtime pack(s)…`
        patchPrepInPlace()
        runtimes = await invoke<Package[]>('install_runtimes', {
          larpExe: ctx.config.paths.larpExe,
          id: null,
        })
        const stillMissing = runtimes.filter((r) => !r.optional && r.status !== 'Verified')
        if (stillMissing.length > 0) {
          throw new Error(
            isAr
              ? `تعذر التحقق من ${stillMissing.length} حزم تشغيل أساسية (${stillMissing.map((r) => r.title || r.id).join(', ')}).`
              : `Could not verify ${stillMissing.length} required runtime(s): ${stillMissing.map((r) => r.title || r.id).join(', ')}.`,
          )
        }
      }

      // 3. Install VC++ Redistributable if preflight flagged it.
      if (!preflight && targetGameDir) {
        await refreshPreflight(targetGameDir).catch(() => undefined)
      }
      const needsVc = preflight?.checks?.some((c) => c.id.toLowerCase().includes('vcpp') && c.level !== 'green')
      if (needsVc) {
        prepMsg = isAr ? 'جارٍ تثبيت حزمة Microsoft Visual C++…' : 'Installing Microsoft Visual C++ Runtime…'
        patchPrepInPlace()
        const vcRes = await invoke<VcppInstallResult>('install_vcpp_runtime')
        if (vcRes.cancelled) {
          throw new Error(isAr ? vcRes.messageAr : vcRes.messageEn)
        } else if (!vcRes.ok) {
          throw new Error(isAr ? vcRes.messageAr : vcRes.messageEn)
        } else if (vcRes.rebootRecommended) {
          prepMsg = isAr ? vcRes.messageAr : vcRes.messageEn
          patchPrepInPlace()
        }
      }

      // 4. Apply safe non-reboot PC health fixes.
      prepMsg = isAr ? 'جارٍ تطبيق إصلاحات النظام الآمنة…' : 'Applying safe PC health fixes…'
      patchPrepInPlace()
      const checks = await invoke<SetupCheck[]>('pc_checks', {
        config: ctx.config,
        console: ctx.config.launch.console || null,
        texture: null,
      })
      const safeIds = checks
        .filter((c) => c.status !== 'ok' && c.fix && !c.reboot && !['driver', 'preset', 'nvprofile'].includes(c.id))
        .map((c) => c.id)
      if (safeIds.length > 0) {
        const batch = await invoke<BatchFixReport>('pc_fix_batch', { config: ctx.config, ids: safeIds })
        if (batch?.failed && batch.failed.length > 0) {
          const names = batch.failed.map((f) => `${f.id}: ${f.error}`).join(', ')
          throw new Error(
            isAr ? `تعذّر تطبيق بعض الإصلاحات الآمنة (${names}).` : `Some PC fixes failed (${names}).`,
          )
        }
      }

      // 5. Always pre-install Arabic localization pack on disk (default English/off until toggled).
      const desiredArabicMode =
        ctx.config.arabicMode === 'full' || ctx.config.arabicMode === 'subtitles'
          ? ctx.config.arabicMode
          : 'off'
      const desiredArabicFont = ctx.config.arabicFont || 'ibm_plex'
      const arStatus = await invoke<ArabicModStatus>('arabic_mod_status', {
        larpExe: ctx.config.paths.larpExe,
        fallbackFont: desiredArabicFont,
      })
      if (
        !arStatus.installed ||
        arStatus.missingCount > 0 ||
        arStatus.activeMode !== desiredArabicMode ||
        arStatus.activeFont !== desiredArabicFont
      ) {
        prepMsg = isAr
          ? 'جارٍ تجهيز حزمة التعريب (جاهزة للتفعيل في أي وقت)…'
          : 'Pre-installing Arabic language pack (ready to toggle anytime)…'
        patchPrepInPlace()
        await invoke('set_arabic_mod', {
          larpExe: ctx.config.paths.larpExe,
          mode: desiredArabicMode,
          font: desiredArabicFont,
          downloadIfMissing: true,
          preinstallPack: true,
        })
      }

      prepDone = true
      prepError = false
      prepPct = 100
      prepMsg = isAr
        ? 'تم تجهيز جميع الحزم والتعريفات والإصلاحات بنجاح!'
        : 'All required runtimes, drivers & PC checks are ready!'
      return true
    } catch (err) {
      prepDone = false
      prepError = true
      prepPct = null
      prepMsg = isAr ? `فشل التجهيز: ${String(err)}` : `Preparation failed: ${String(err)}`
      return false
    } finally {
      prepBusy = false
      if (!disposed) render()
    }
  }

  const goToStep = async (n: number) => {
    if (disposed || busy || prepBusy || n < 1 || n > 5 || n === step) return
    if (!canVisitStep(n)) return
    if (step === 4 && dlRunning && n < 4) {
      pendingNavStep = n
      showPauseBackConfirm = true
      render()
      return
    }
    if (step === 1 && n > 1) {
      langConfirmed = true
    }
    if (step === 2 && n > 2 && targetGameDir) {
      busy = true
      try {
        await commitTargetGameDir(targetGameDir)
      } finally {
        busy = false
      }
      if (disposed) return
    }
    showPauseBackConfirm = false
    pendingNavStep = null
    step = n
    if (n > 1) savedStepFallbackWarn = false
    statusMsg = ''
    if (step === 2 && targetGameDir && !preflight) {
      void refreshPreflight(targetGameDir)
    }
    render()
  }

  const finishOnboarding = async (launchNow: boolean) => {
    if (busy || prepBusy) return
    savedStepFallbackWarn = false
    const isAr = getLang() === 'ar'
    if (targetGameDir && ctx.config.paths.gameDir !== targetGameDir) {
      await commitTargetGameDir(targetGameDir)
    }
    if (launchNow && !prepDone) {
      const ok = await prepareEverything()
      if (!ok) {
        statusKind = 'err'
        statusMsg = isAr
          ? 'تعذر إكمال تجهيز الجهاز. راجع الخطأ أعلاه واضغط إعادة المحاولة.'
          : 'PC preparation failed. Review the error above and click Retry.'
        if (!disposed) render()
        return
      }
    }
    busy = true
    statusMsg = ''
    render()
    try {
      if (!launchNow && !existingLmb) {
        await invoke('lmb_reset_to_recommended').catch(() => undefined)
        existingLmb = true
      }
      const shouldApplyOptimize = launchNow && optOptimize
      const res = await invoke<{
        steamWarning?: string | null
        config?: typeof ctx.config
        cacheDir?: string | null
        larpExe?: string | null
      }>('complete_onboarding', {
        applyOptimize: shouldApplyOptimize,
        tierId: shouldApplyOptimize ? selectedTier : null,
        overwriteExistingLmb: launchNow && optOptimize,
        createShortcut: true,
        addToSteam: launchNow && optSteam && steam.installed,
      })
      if (!existingLmb && !existingGameDetected) {
        try {
          localStorage.setItem('dukkan.whatsNew.v3.seen', '1')
        } catch {
          // Ignore storage quota errors
        }
      }
      const baseCfg =
        res?.config && res.config.paths
          ? res.config
          : (await invoke<{ config?: typeof ctx.config }>('bootstrap').catch(() => null))?.config ?? {
              ...ctx.config,
              paths: {
                ...ctx.config.paths,
                cacheDir: res?.cacheDir || ctx.config.paths.cacheDir,
                larpExe: res?.larpExe || ctx.config.paths.larpExe,
              },
              onboardingCompleted: true,
              prefsWizardVersion: 1,
              hardwareTier: shouldApplyOptimize ? selectedTier : ctx.config.hardwareTier,
              autoTuneMode: (shouldApplyOptimize ? selectedTier : ctx.config.autoTuneMode) as typeof ctx.config.autoTuneMode,
            }
      const prevMode = baseCfg.arabicMode ?? ctx.config.arabicMode ?? 'off'
      const prevFont = baseCfg.arabicFont ?? ctx.config.arabicFont ?? 'ibm_plex'
      let nextMode = prevMode
      let nextFont = prevFont
      if (gameLangMode !== prevMode || (gameLangMode !== 'off' && arabicFont !== prevFont)) {
        const resolvedLarpExe = baseCfg.paths.larpExe || res?.larpExe || ctx.config.paths.larpExe
        try {
          const arStatus = await invoke<ArabicModStatus>('set_arabic_mod', {
            larpExe: resolvedLarpExe,
            mode: gameLangMode,
            font: arabicFont,
            downloadIfMissing: true,
          })
          nextMode = arStatus?.activeMode ?? gameLangMode
          nextFont = arStatus?.activeFont ?? arabicFont
        } catch (arErr) {
          // Onboarding is already committed on disk; preserve selected Arabic mode so Play retries automatically.
          nextMode = gameLangMode
          nextFont = arabicFont
          statusKind = 'warn'
          statusMsg = isAr
            ? `تم إكمال الإعداد، وسيتم تنزيل حزمة اللغة العربية تلقائياً عند التشغيل (${String(arErr)})`
            : `Setup finished; the Arabic pack will retry automatically when you press Play (${String(arErr)})`
        }
      }
      ctx.setConfig({
        ...baseCfg,
        arabicMode: nextMode,
        arabicFont: nextFont,
        launch: { ...baseCfg.launch, inputMode },
      })
      await ctx.saveConfig()
      if (res?.steamWarning) {
        statusKind = 'warn'
        statusMsg = String(res.steamWarning)
      }
      await ctx.switchAppMode('full')
    } catch (err) {
      statusKind = 'err'
      statusMsg = isAr ? `تعذر إنهاء الإعداد: ${String(err)}` : `Could not finish setup: ${String(err)}`
    } finally {
      busy = false
      if (!disposed) render()
    }
  }

  const renderStepContent = (isAr: boolean): string => {
    if (step === 1) {
      const currentLang = getLang()
      const langLocked = dlRunning || prepBusy || busy
      return `
        <div class="wiz-stage-scroll" style="justify-content:center;">
          <div style="display:flex;flex-direction:column;gap:8px;max-width:560px;width:100%;margin:0 auto;">
            <span class="vc-badge vc-badge-accent" style="align-self:flex-start;">${isAr ? 'الخطوة 1 من 5' : 'Step 1 of 5'}</span>
            <h1 style="margin:4px 0 0;">${isAr ? 'اختر لغة المشغّل' : 'Choose Launcher Language'}</h1>
            <p class="wiz-lead">${isAr ? 'يمكنك تغيير لغة الواجهة لاحقاً في أي وقت من الإعدادات.' : 'You can switch the launcher language anytime later in Settings.'}</p>
            <div class="v31-lang-grid" role="group" aria-label="${isAr ? 'لغة المشغّل' : 'Launcher Language'}" style="margin-top:10px;">
              <button type="button" class="v31-lang-card${currentLang === 'en' ? ' is-active' : ''}" data-wiz-pick-lang="en" aria-pressed="${currentLang === 'en' ? 'true' : 'false'}" ${langLocked ? 'disabled' : ''}>
                <strong dir="ltr">English</strong>
                <small dir="ltr">Left-to-right interface</small>
              </button>
              <button type="button" class="v31-lang-card${currentLang === 'ar' ? ' is-active' : ''}" data-wiz-pick-lang="ar" aria-pressed="${currentLang === 'ar' ? 'true' : 'false'}" ${langLocked ? 'disabled' : ''}>
                <strong dir="rtl">العربية</strong>
                <small dir="rtl">واجهة من اليمين إلى اليسار</small>
              </button>
            </div>
            ${statusMsg ? `<div class="wiz-banner${statusKind === 'err' ? ' is-err' : statusKind === 'warn' ? ' is-warn' : ' is-ok'}" role="${statusKind === 'err' ? 'alert' : 'status'}" style="margin-top:6px;">${isAr ? formatBidiTokens(statusMsg) : esc(statusMsg)}</div>` : ''}
          </div>
        </div>
        <div class="wiz-footer" style="justify-content:flex-end;">
          <button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="wizNext1" ${langLocked ? 'disabled' : ''}><span>${isAr ? 'متابعة' : 'Continue'}</span>${ICON_ARROW_RIGHT}</button>
        </div>
      `
    }

    if (step === 2) {
      const checks = preflight?.checks ?? []
      const selectedDrive = drives.find((d) => (d.rootPath || d.letter).toLowerCase() === selectedRoot.toLowerCase())
      const selectedDriveKind = selectedDrive ? deriveDriveKind(selectedDrive) : ''
      const hddBlocked = Boolean(preflight && !preflight.canProceed && !existingGameDetected && !verifiedExistingOnHdd)
      const isConfirmedHddBlock =
        hddBlocked &&
        (selectedDriveKind === 'hdd' ||
          checks.some((c) => c.id.toLowerCase().includes('drive') && c.level === 'red'))
      const canContinueStep2 =
        Boolean(targetGameDir) &&
        Boolean(preflight?.canProceed || existingGameDetected || verifiedExistingOnHdd)

      return `
        <div class="wiz-stage-scroll is-step2">
          <div>
            <span class="vc-badge vc-badge-accent">${isAr ? 'الخطوة 2 من 5' : 'Step 2 of 5'}</span>
            <h1 style="margin-top:4px;">${isAr ? 'فحص الجهاز واختيار القرص' : 'PC Check & Pick Your SSD'}</h1>
            <p class="wiz-lead">${isAr ? formatBidiTokens('اختر قرص SSD بمساحة كافية وسيتم تنظيم ملفات اللعبة تلقائياً.') : 'Choose a fast SSD with enough free space — we organize everything for you.'}</p>
          </div>
          <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;">
            <strong style="font-size:12.5px;">${isAr ? 'اختر قرص التثبيت' : 'Choose Install Drive'}</strong>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizBrowseBtn" ${busy ? 'disabled' : ''}>${isAr ? 'اختيار مجلد يدوياً…' : 'Browse custom folder…'}</button>
          </div>
          <div class="wiz-drive-grid">
            ${drives
              .map((d) => {
                const root = d.rootPath || d.letter
                const kind = deriveDriveKind(d)
                const badgeCls = kind === 'ssd' ? 'vc-badge-ok' : kind === 'hdd' ? 'vc-badge-danger' : 'vc-badge-warn'
                const badgeLabel =
                  kind === 'ssd'
                    ? 'SSD'
                    : kind === 'hdd'
                      ? 'HDD'
                      : isAr ? 'غير مؤكد' : 'SSD?'
                const active =
                  selectedRoot.toLowerCase() === root.toLowerCase() ||
                  (targetGameDir && targetGameDir.toLowerCase().startsWith(root.toLowerCase()))
                return `<button type="button" class="wiz-drive-card${active ? ' is-active' : ''}" data-wiz-drive="${esc(root)}" ${busy ? 'disabled' : ''}>
                  <div style="display:flex;justify-content:space-between;align-items:center;gap:4px;">
                    <strong style="font-size:12.5px;">${bdi(d.letter || root)}</strong>
                    <span class="vc-badge ${badgeCls}" style="font-size:10px;padding:1px 6px;">${kind === 'unknown' ? esc(badgeLabel) : bdi(badgeLabel)}</span>
                  </div>
                  <span style="font-size:11px;color:#cbd5e1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">${esc(d.label || (isAr ? 'قرص محلي' : 'Local Drive'))}</span>
                  <span style="font-size:11px;color:#94a3b8;">${bdi(fmtSize(d.freeBytes))} ${isAr ? 'متاحة' : 'free'}</span>
                </button>`
              })
              .join('')}
          </div>
          ${targetGameDir ? `<div class="wiz-banner" style="padding:6px 10px;font-size:11.5px;display:flex;flex-direction:column;gap:3px;">
            <div>${isAr ? 'مجلد ملفات اللعبة:' : 'Game Files:'} ${bdi(targetGameDir)}</div>
            ${targetEngineDir ? `<div style="color:#cbd5e1;">${isAr ? 'المحرك وكاش المظللات (~6–8 GB، خارج ملفات اللعبة):' : 'Engine & Shader Cache (~6–8 GB, outside Game Files):'} ${bdi(targetCacheDir || targetEngineDir)}</div>` : ''}
          </div>` : ''}
          ${
            isConfirmedHddBlock
              ? `<div class="wiz-banner is-err" style="padding:7px 10px;font-size:11.5px;display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;">
                  <span>${isAr ? formatBidiTokens('التحميل الجديد يتطلب قرص SSD ولا يمكن المتابعة على HDD. إذا كانت اللعبة موجودة لديك مسبقاً يمكنك فحص المجلد.') : 'New downloads require an SSD and cannot continue on HDD. If your game is already here, verify the existing folder.'}</span>
                  <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizVerifyExistingBtn" ${busy ? 'disabled' : ''}>${isAr ? 'فحص مجلد موجود' : 'Verify existing folder'}</button>
                </div>`
              : existingFolderWarning
                ? `<div class="wiz-banner is-warn" style="padding:7px 10px;font-size:11.5px;">${isAr ? formatBidiTokens(existingFolderWarning) : esc(existingFolderWarning)}</div>`
                : ''
          }
          ${
            checks.length > 0
              ? `<div class="wiz-check-grid">
                  ${checks
                    .map((c) => {
                      const cls = c.level === 'green' ? 'vc-badge-ok' : c.level === 'yellow' ? 'vc-badge-warn' : 'vc-badge-danger'
                      const needsVc = c.id.toLowerCase().includes('vcpp') && c.level !== 'green'
                      const title = isAr ? c.titleAr : c.titleEn
                      return `<div class="wiz-check-row">
                        <span title="${esc(title)}">${isAr ? formatBidiTokens(title) : esc(title)}</span>
                        <div style="display:flex;align-items:center;gap:5px;flex-shrink:0;">
                          ${needsVc ? `<button type="button" class="vc-btn vc-btn-primary vc-btn-sm" style="padding:2px 8px;font-size:10.5px;" id="wizInstallVcBtn" ${busy ? 'disabled' : ''}>${isAr ? 'تثبيت' : 'Install'}</button>` : ''}
                          <span class="vc-badge ${cls}" style="font-size:10px;padding:1px 6px;">${esc(c.level === 'green' ? (isAr ? 'ممتاز' : 'Ready') : c.level === 'yellow' ? (isAr ? 'ملاحظة' : 'Check') : (isAr ? 'يحتاج إجراء' : 'Action'))}</span>
                        </div>
                      </div>`
                    })
                    .join('')}
                </div>`
              : ''
          }
          ${statusMsg ? `<div class="wiz-banner${statusKind === 'err' ? ' is-err' : statusKind === 'warn' ? ' is-warn' : statusKind === 'ok' ? ' is-ok' : ''}" style="padding:6px 10px;font-size:11.5px;">${isAr ? formatBidiTokens(statusMsg) : esc(statusMsg)}</div>` : ''}
        </div>
        <div class="wiz-footer">
          <button type="button" class="vc-btn vc-btn-ghost" id="wizBack2" ${busy ? 'disabled' : ''}>${ICON_ARROW_LEFT}<span>${isAr ? 'رجوع' : 'Back'}</span></button>
          <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap;justify-content:flex-end;">
            <span style="font-size:12px;color:#94a3b8;">${canContinueStep2 ? (isAr ? '✓ الجهاز والقرص جاهزان للمتابعة.' : '✓ PC & drive ready to continue.') : (isAr ? 'اختر قرص SSD متوافقاً للمتابعة.' : 'Select a compatible SSD to continue.')}</span>
            <button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="wizNext2" ${!canContinueStep2 || busy ? 'disabled' : ''}><span>${isAr ? 'متابعة إلى التفعيل' : 'Continue to Activation'}</span>${ICON_ARROW_RIGHT}</button>
          </div>
        </div>
      `
    }

    if (step === 3) {
      return `
        <div class="wiz-stage-scroll">
          <div>
            <span class="vc-badge vc-badge-accent">${isAr ? 'الخطوة 3 من 5' : 'Step 3 of 5'}</span>
            <h1 style="margin-top:8px;">${isAr ? 'أدخل رمز التفعيل' : 'Enter Your Activation Code'}</h1>
            <p class="wiz-lead">${isAr ? 'الصق رمز DKN الذي وصلك من طلبك في دكّان الألعاب أو عبر واتساب.' : 'Paste the DKN code from your Dukkan Games order or WhatsApp.'}</p>
          </div>
          ${
            activationValid
              ? `<div class="wiz-banner is-ok" style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">
                  <span>✓ ${isAr ? 'تم التحقق من التفعيل على هذا الجهاز — يمكنك المتابعة مباشرة.' : 'Activation verified on this PC — ready to continue.'}</span>
                  <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizToggleAltCode">${showAltCodeInput ? (isAr ? 'إخفاء الحقل' : 'Hide input') : (isAr ? 'استخدام رمز آخر' : 'Use a different code')}</button>
                </div>`
              : ''
          }
          ${
            !activationValid || showAltCodeInput
              ? `<div class="vc-card" style="display:flex;flex-direction:column;gap:12px;">
                  <div style="display:flex;gap:8px;align-items:center;">
                    <input type="text" dir="ltr" class="wiz-code-input" id="wizCodeInput" placeholder="DKN-XXXX-XXXX-XXXX" value="${esc(codeDraft)}" autocomplete="off" spellcheck="false" />
                    <button type="button" class="vc-btn vc-btn-ghost" id="wizPasteBtn" ${busy ? 'disabled' : ''}>${isAr ? 'لصق' : 'Paste'}</button>
                  </div>
                  <div style="display:flex;gap:8px;flex-wrap:wrap;">
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizBuyBtn">${isAr ? 'لا تملك رمزاً؟ اشترِ كود (5 دنانير)' : 'Need a code? Buy 1-PC Code (5 JOD)'}</button>
                    <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizWaBtn">${isAr ? 'مساعدة واتساب' : 'WhatsApp Help'}</button>
                  </div>
                </div>`
              : ''
          }
          ${statusMsg ? `<div class="wiz-banner${statusKind === 'err' ? ' is-err' : statusKind === 'warn' ? ' is-warn' : statusKind === 'ok' ? ' is-ok' : ''}">${isAr ? formatBidiTokens(statusMsg) : esc(statusMsg)}</div>` : ''}
        </div>
        <div class="wiz-footer">
          <button type="button" class="vc-btn vc-btn-ghost" id="wizBack3" ${busy ? 'disabled' : ''}>${ICON_ARROW_LEFT}<span>${isAr ? 'رجوع' : 'Back'}</span></button>
          <div style="display:flex;gap:8px;align-items:center;">
            ${
              activationValid
                ? `${showAltCodeInput ? `<button type="button" class="vc-btn vc-btn-ghost" id="wizActivateBtn" ${busy ? 'disabled' : ''}>${busy ? (isAr ? 'جارٍ التحقق…' : 'Checking…') : (isAr ? 'تحديث الرمز' : 'Verify New Code')}</button>` : ''}
                   <button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="wizNext3" ${busy ? 'disabled' : ''}><span>${isAr ? 'متابعة إلى التحميل' : 'Continue to Download'}</span>${ICON_ARROW_RIGHT}</button>`
                : `<button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="wizActivateBtn" ${busy ? 'disabled' : ''}><span>${busy ? (isAr ? 'جارٍ التحقق…' : 'Checking…') : (isAr ? 'تفعيل والمتابعة' : 'Activate & Continue')}</span>${busy ? '' : ICON_ARROW_RIGHT}</button>`
            }
          </div>
        </div>
      `
    }

    if (step === 4) {
      const pct =
        dlProgress && dlProgress.totalBytes > 0
          ? Math.min(100, Math.round((dlProgress.bytesDone / dlProgress.totalBytes) * 100))
          : dlDone
            ? 100
            : 0
      const mbps = dlProgress && dlProgress.speedBps > 0 ? `${(dlProgress.speedBps / (1024 * 1024)).toFixed(1)} MB/s` : '—'
      return `
        <div class="wiz-stage-scroll">
          <div>
            <span class="vc-badge vc-badge-accent">${isAr ? 'الخطوة 4 من 5' : 'Step 4 of 5'}</span>
            <h1 style="margin-top:8px;">${isAr ? 'تحميل اللعبة وتجهيز المكوّنات الأساسية' : 'Download Game & Essential Runtimes'}</h1>
            <p class="wiz-lead">${isAr ? 'تحميل سريع وآمن مع إمكانية الإيقاف والاستئناف في أي وقت.' : 'Automatic high-speed download with safe pause & resume anytime.'}</p>
          </div>
          <div class="vc-card" style="display:flex;flex-direction:column;gap:12px;">
            <div style="display:flex;justify-content:space-between;align-items:baseline;">
              <strong id="wizDlPct" style="font-size:32px;">${bdi(`${pct}%`)}</strong>
              <div style="display:flex;gap:12px;font-size:12.5px;color:#cbd5e1;">
                <span id="wizDlBytes">${dlProgress ? bdi(`${fmtSize(dlProgress.bytesDone)} / ${fmtSize(dlProgress.totalBytes)}`) : bdi('0.0 GB')}</span>
                <span id="wizDlSpeed" style="color:#38bdf8;font-weight:700;">${bdi(mbps)}</span>
                <span id="wizDlEta">${esc(fmtEta(dlProgress?.etaSeconds, isAr))}</span>
              </div>
            </div>
            <div class="vc-progress-track"><div class="vc-progress-fill" id="wizDlFill" style="width:${pct}%"></div></div>
            <span id="wizDlFile" style="font-size:12px;color:#94a3b8;">${esc(dlProgress?.currentFile ? dlProgress.currentFile : dlDone ? (isAr ? 'اكتمل التحميل والتجهيز!' : 'Download & runtime setup complete!') : (isAr ? 'اضغط بدء التحميل للمتابعة.' : 'Press Start Download to begin.'))}</span>
            <div style="display:flex;gap:8px;flex-wrap:wrap;">
              ${
                dlRunning
                  ? `<button type="button" class="vc-btn vc-btn-danger" id="wizPauseDl" ${dlPausePending ? 'disabled' : ''}>${dlPausePending ? (isAr ? 'جارٍ الإيقاف…' : 'Pausing…') : (isAr ? 'إيقاف مؤقت' : 'Pause')}</button>`
                  : existingGameDetected || dlDone
                    ? `<button type="button" class="vc-btn vc-btn-primary" id="wizVerifyFilesBtn" ${busy ? 'disabled' : ''}>${isAr ? 'فحص الملفات' : 'Verify Files'}</button>
                       <button type="button" class="vc-btn vc-btn-ghost" id="wizRedlBtn" ${busy ? 'disabled' : ''}>${isAr ? 'إعادة تحميل اللعبة' : 'Re-download Game'}</button>`
                    : `<button type="button" class="vc-btn vc-btn-primary" id="wizStartDl" ${busy ? 'disabled' : ''}>${isAr ? 'بدء / استئناف التحميل' : 'Start / Resume Download'}</button>`
              }
            </div>
            ${
              showPauseBackConfirm && dlRunning
                ? `<div class="wiz-banner is-warn" style="display:flex;flex-direction:column;gap:8px;">
                    <span>${isAr ? 'التحميل جارٍ حالياً. هل تريد إيقافه مؤقتاً والرجوع للخطوة السابقة؟' : 'Download is currently running. Pause it and go back?'}</span>
                    <div style="display:flex;gap:8px;flex-wrap:wrap;">
                      <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="wizConfirmPauseBack">${isAr ? 'إيقاف مؤقت والرجوع' : 'Pause & Go Back'}</button>
                      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizCancelPauseBack">${isAr ? 'البقاء هنا' : 'Stay Here'}</button>
                    </div>
                  </div>`
                : ''
            }
            ${
              !dlRunning && redlConfirmStep === 1
                ? `<div class="wiz-banner is-err" style="display:flex;flex-direction:column;gap:8px;">
                    <span>${isAr ? formatBidiTokens('هل تريد إعادة تحميل ملفات اللعبة؟ لن يتم حذف ملفات الحفظ أو مجلد SavesVault أو bindings.ini أو controls.ini أو activation-receipt.json أبداً.') : 'Re-download game files? Your saves, SavesVault, bindings.ini, controls.ini, and activation-receipt.json will NEVER be deleted.'}</span>
                    <div style="display:flex;gap:8px;flex-wrap:wrap;">
                      <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="wizRedlConfirm1">${isAr ? 'متابعة للتأكيد' : 'Continue to Confirm'}</button>
                      <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizRedlCancel">${isAr ? 'إلغاء' : 'Cancel'}</button>
                    </div>
                  </div>`
                : !dlRunning && redlConfirmStep === 2
                  ? `<div class="wiz-banner is-err" style="display:flex;flex-direction:column;gap:8px;">
                      <span>${isAr ? formatBidiTokens('تأكيد نهائي: سيتم بدء إعادة تحميل اللعبة الآن. تبقى ملفات الحفظ وSavesVault وbindings.ini وcontrols.ini وactivation-receipt.json محفوظة بالكامل.') : 'Final confirmation: Game re-download will begin now. Your saves, SavesVault, bindings.ini, controls.ini, and activation-receipt.json remain 100% untouched.'}</span>
                      <div style="display:flex;gap:8px;flex-wrap:wrap;">
                        <button type="button" class="vc-btn vc-btn-danger vc-btn-sm" id="wizRedlConfirm2">${isAr ? 'نعم، أعد تحميل اللعبة' : 'Yes, Re-download Game'}</button>
                        <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizRedlCancel">${isAr ? 'إلغاء' : 'Cancel'}</button>
                      </div>
                    </div>`
                  : ''
            }
          </div>
          ${runtimeStatusMsg ? `<div class="wiz-banner is-ok">${isAr ? formatBidiTokens(runtimeStatusMsg) : esc(runtimeStatusMsg)}</div>` : ''}
          ${statusMsg ? `<div class="wiz-banner${statusKind === 'err' ? ' is-err' : statusKind === 'warn' ? ' is-warn' : ' is-ok'}">${isAr ? formatBidiTokens(statusMsg) : esc(statusMsg)}</div>` : ''}
        </div>
        <div class="wiz-footer">
          <button type="button" class="vc-btn vc-btn-ghost" id="wizBack4">${ICON_ARROW_LEFT}<span>${isAr ? 'رجوع' : 'Back'}</span></button>
          <button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="wizNext4" ${!canVisitStep(5) || dlRunning || busy ? 'disabled' : ''}><span>${isAr ? 'الخطوة الأخيرة' : 'Continue to Final Step'}</span>${ICON_ARROW_RIGHT}</button>
        </div>
      `
    }

    // Step 5 — Preferences & Finish
    const vramGb = hw?.vramBytes ? `${(hw.vramBytes / 1024 ** 3).toFixed(1)} GB` : '—'
    return `
      <div class="wiz-stage-scroll" style="gap:8px;">
        <div style="display:flex;align-items:baseline;justify-content:space-between;gap:8px;flex-wrap:wrap;">
          <div>
            <span class="vc-badge vc-badge-ok">${existingGameDetected ? (isAr ? 'تم العثور على نسختك' : 'Existing Install Detected') : (isAr ? 'الخطوة 5 من 5' : 'Step 5 of 5')}</span>
            <h1 style="margin:4px 0 2px;font-size:21px;">${isAr ? 'التفضيلات وإنهاء الإعداد' : 'Preferences & Finish'}</h1>
            <p class="wiz-lead" style="font-size:12px;">${isAr ? 'اخترنا أفضل إعدادات لجهازك على دقة 1080p بدون لمس ملفات الحفظ أو الأزرار.' : 'We matched the best 1080p settings for your PC without touching saves or keybinds.'}</p>
          </div>
        </div>
        <div class="wiz-banner" style="padding:6px 10px;font-size:11.5px;display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
          <span class="vc-badge vc-badge-accent" style="font-size:10px;">${isAr ? formatBidiTokens('الجديد في v3.1.0') : "What's New in v3.1.0"}</span>
          <span>${isAr ? formatBidiTokens('ملفات الحفظ والأزرار محفوظة 100% — كاش المظللات في مجلد DukkanGames Engine، وتجميع المظللات إلزامي عند أول تشغيل.') : 'Saves & keybinds stay 100% safe — shader cache lives in DukkanGames Engine and compiles automatically on first launch.'}</span>
        </div>
        ${
          existingGameDetected
            ? `<div class="wiz-banner is-ok" style="padding:6px 10px;font-size:11.5px;">${isAr ? formatBidiTokens('تم العثور على نسخة GTA VI مثبتة مسبقاً — تم الحفاظ على ملفات الحفظ والأزرار والتفعيل 100%!') : 'Existing GTA VI install detected — your saves, keybinds, and activation are 100% preserved!'}</div>`
            : ''
        }
        <div class="vc-card" style="display:flex;flex-direction:column;gap:8px;padding:10px 12px;">
          <div style="display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap;gap:6px;font-size:12px;">
            <strong>${bdi(hw?.gpu ?? (isAr ? 'جارٍ الكشف…' : 'Detecting GPU…'))}</strong>
            <span style="color:#94a3b8;">${bdi(`VRAM ${vramGb}`)} · ${isAr ? `${bdi(String(hw?.logicalCores ?? '—'))} مسار` : bdi(`${hw?.logicalCores ?? '—'} threads`)}</span>
          </div>
          <div class="wiz-tier-grid" style="grid-template-columns:repeat(3,minmax(0,1fr));gap:6px;">
            ${TIERS.map((tier) => {
              const isRec = recommendedTier === tier.id
              const active = selectedTier === tier.id
              const titleHtml = tier.memTag ? `${esc(isAr ? tier.ar : tier.en)} ${bdi(tier.memTag)}` : esc(isAr ? tier.ar : tier.en)
              return `<button type="button" class="wiz-tier-card${active ? ' is-active' : ''}" data-wiz-tier="${tier.id}" aria-pressed="${active ? 'true' : 'false'}" style="padding:7px 9px;gap:2px;">
                <span class="vc-badge vc-badge-ok" data-wiz-rec="${tier.id}" style="align-self:flex-start;font-size:9px;${isRec ? '' : 'display:none;'}">★ ${isAr ? 'الأنسب' : 'Best Fit'}</span>
                <strong style="font-size:12px;">${titleHtml}</strong>
                <small style="font-size:10.5px;">${isAr ? formatBidiTokens(tier.descAr) : esc(tier.descEn)}</small>
              </button>`
            }).join('')}
          </div>
        </div>
        ${(() => {
          const detectedVramGib = hw?.vramBytes ? hw.vramBytes / 1024 ** 3 : null
          const reqVram = resolvePresetRecommendedVram(selectedTier, lmbPresets)
          const showWarn =
            detectedVramGib !== null &&
            reqVram !== null &&
            reqVram > detectedVramGib + 0.5
          return `<div id="wizHighEndWarn" class="v31-vram-warn wiz-banner is-warn" role="alert" style="padding:7px 10px;font-size:11.5px;display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;"${showWarn ? '' : ' hidden'}>
            <div>
              <strong>${esc(tText('ovh.prefs.prefsVramWarningTitle'))}</strong>
              <span id="wizHighEndWarnBody" style="margin-inline-start:6px;">${tHtml('ovh.prefs.prefsVramWarningBody', { presetVram: `${reqVram ?? 0} GB`, gpuVram: detectedVramGib !== null ? `${detectedVramGib.toFixed(1)} GB` : '—' })}</span>
            </div>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizUseRecPresetBtn"${selectedTier === recommendedTier ? ' hidden' : ''}>${esc(tText('ovh.prefs.prefsPickRecommended'))}</button>
          </div>`
        })()}
        ${
          hasBindingsIni
            ? `<div class="wiz-banner is-ok" style="padding:5px 10px;font-size:11px;">${esc(tText('ovh.prefs.prefsBindingsKept'))}</div>`
            : ''
        }
        <div class="v31-prefs-inline-row">
          <div class="v31-prefs-section">
            <strong class="v31-prefs-label">${esc(tText('ovh.prefs.prefsGameLang'))}</strong>
            <div class="v31-prefs-pills" role="group" aria-label="${esc(tText('ovh.prefs.prefsGameLang'))}">
              ${(
                [
                  { id: 'off', en: 'English', ar: 'English' },
                  { id: 'subtitles', en: 'AR Subtitles', ar: 'ترجمة عربية' },
                  { id: 'full', en: 'AR Full', ar: 'تعريب كامل' },
                ] as Array<{ id: ArabicMode; en: string; ar: string }>
              )
                .map(
                  (opt) =>
                    `<button type="button" class="v31-prefs-pill${gameLangMode === opt.id ? ' is-active' : ''}" data-wiz-glang="${opt.id}" aria-pressed="${gameLangMode === opt.id ? 'true' : 'false'}" ${busy || prepBusy ? 'disabled' : ''}>${esc(isAr ? opt.ar : opt.en)}</button>`,
                )
                .join('')}
            </div>
            ${
              gameLangMode !== 'off'
                ? `<div class="v31-prefs-font-row">
                    <label for="wizArabicFont" class="v31-prefs-label">${esc(tText('ovh.prefs.prefsFont'))}</label>
                    <select id="wizArabicFont" class="v31-prefs-select" ${busy || prepBusy ? 'disabled' : ''}>
                      ${PREFS_FONTS.map(
                        (f) =>
                          `<option value="${f.id}"${arabicFont === f.id ? ' selected' : ''}>${esc(isAr ? f.ar : f.en)}</option>`,
                      ).join('')}
                    </select>
                  </div>`
                : ''
            }
          </div>
          <div class="v31-prefs-section">
            <strong class="v31-prefs-label">${esc(tText('ovh.prefs.prefsInput'))}</strong>
            <div class="v31-prefs-pills" role="group" aria-label="${esc(tText('ovh.prefs.prefsInput'))}">
              ${(
                [
                  { id: 'mnk', en: 'Keyboard & Mouse', ar: 'كيبورد وماوس' },
                  { id: 'playstation', en: 'PlayStation', ar: 'PlayStation' },
                  { id: 'xbox', en: 'Xbox', ar: 'Xbox' },
                ] as Array<{ id: InputMode; en: string; ar: string }>
              )
                .map(
                  (opt) =>
                    `<button type="button" class="v31-prefs-pill${inputMode === opt.id ? ' is-active' : ''}" data-wiz-input="${opt.id}" aria-pressed="${inputMode === opt.id ? 'true' : 'false'}" ${busy || prepBusy ? 'disabled' : ''}>${esc(isAr ? opt.ar : opt.en)}</button>`,
                )
                .join('')}
            </div>
          </div>
        </div>
        <div style="display:flex;flex-direction:column;gap:5px;">
          <label class="wiz-check-option" style="padding:6px 10px;gap:8px;">
            <input type="checkbox" id="wizOptOptimize"${optOptimize ? ' checked' : ''} />
            <div style="font-size:12px;">
              <strong>${existingLmb ? (isAr ? 'إعادة ضبط وتطبيق المستوى المختار' : 'Reset & apply selected preset') : (isAr ? 'تحسين GTA VI تلقائياً لجهازي' : 'Optimize GTA VI for my PC')}</strong>
              <span style="font-size:11px;color:${lmbMismatchHint ? '#fcd34d' : '#94a3b8'};margin-inline-start:6px;">${(() => {
                if (!existingLmb) {
                  return isAr
                    ? formatBidiTokens('DLSS وتوليد الإطارات على 1080p بدون لمس الحفظ أو الأزرار.')
                    : 'DLSS & Frame Gen at 1080p — saves & keybinds untouched.'
                }
                if (!lmbMismatchHint) {
                  return isAr
                    ? 'اتركه غير مفعّل للاحتفاظ بإعدادات الرسوميات الحالية.'
                    : 'Leave unchecked to keep your existing graphics settings.'
                }
                if (isAr) {
                  return formatBidiTokens(
                    lmbHighStreamBudget
                      ? 'تم اكتشاف إعدادات سابقة غير مضبوطة لبطاقة 6 GB (ميزانية بث مرتفعة). يُنصح بإبقاء الخيار مفعّلاً لتطبيق وضع Ultra-Low · 6 GB الآمن.'
                      : 'إعدادات الرسوميات الحالية لا تطابق المستوى الأنسب لجهازك — يُنصح بإبقاء الخيار مفعّلاً لتطبيق الضبط الموصى به.',
                  )
                }
                return lmbHighStreamBudget
                  ? 'Existing settings have an unoptimized VRAM budget for 6 GB GPUs — keep checked to apply safe Ultra-Low · 6 GB tuning.'
                  : 'Your existing graphics preset does not match the recommended tier for your GPU — keep checked to apply the recommended preset.'
              })()}</span>
            </div>
          </label>
          <label class="wiz-check-option" style="padding:6px 10px;gap:8px;">
            <input type="checkbox" id="wizOptShortcut" checked disabled />
            <div style="font-size:12px;">
              <strong>${isAr ? formatBidiTokens('إنشاء اختصار التشغيل السريع لـ Grand Theft Auto VI') : 'Create Grand Theft Auto VI Quick Play Icon'}</strong>
              <span style="font-size:11px;color:#94a3b8;margin-inline-start:6px;">${isAr ? 'سطح المكتب وقائمة ابدأ.' : 'Desktop & Start Menu.'}</span>
            </div>
          </label>
          <label class="wiz-check-option${!steam.installed ? ' is-disabled' : ''}" style="padding:6px 10px;gap:8px;">
            <input type="checkbox" id="wizOptSteam"${optSteam ? ' checked' : ''} ${!steam.installed ? 'disabled' : ''} />
            <div style="font-size:12px;">
              <strong>${isAr ? formatBidiTokens('إضافة Grand Theft Auto VI إلى Steam') : 'Add Grand Theft Auto VI to Steam'}</strong>
              <span style="font-size:11px;color:#94a3b8;margin-inline-start:6px;">${steam.installed ? (isAr ? 'غلاف اللعبة + نافذة التشغيل السريع.' : 'Custom cover art + Quick Play popup.') : (isAr ? 'Steam غير مثبت حالياً.' : 'Steam not detected.')}</span>
            </div>
          </label>
        </div>
        <div class="vc-card" style="display:flex;flex-direction:column;gap:6px;padding:9px 12px;">
          <div style="display:flex;align-items:center;justify-content:space-between;gap:10px;flex-wrap:wrap;">
            <div>
              <strong style="font-size:12.5px;">${isAr ? 'تجهيز الجهاز الكامل' : 'Complete PC Preparation'}</strong>
              <div style="font-size:11px;color:#94a3b8;">${isAr ? `${bdi('DLSS, XeSS, FSR, Streamline, D3D12, SDL3, VC++')} وإصلاحات النظام الآمنة.` : 'DLSS, XeSS, FSR, Streamline, D3D12, SDL3, VC++ & safe PC fixes.'}</div>
            </div>
            <button type="button" class="vc-btn ${prepDone ? 'vc-btn-ghost' : prepError ? 'vc-btn-danger' : 'vc-btn-primary'} vc-btn-sm" id="wizPrepAllBtn" ${prepBusy || busy ? 'disabled' : ''}>
              ${prepBusy ? (isAr ? 'جارٍ التجهيز…' : 'Preparing…') : prepDone ? (isAr ? '✓ جاهز' : '✓ Ready') : prepError ? (isAr ? 'إعادة المحاولة' : 'Retry') : (isAr ? 'تجهيز الكل الآن' : 'Prepare Everything Now')}
            </button>
          </div>
          ${prepBusy || prepMsg ? `<div id="wizPrepMsg" style="font-size:11px;color:${prepDone ? '#a7f3d0' : prepError ? '#fca5a5' : '#bae6fd'};">${isAr ? formatBidiTokens(prepMsg) : esc(prepMsg)}</div>` : ''}
          ${prepBusy ? `<div class="vc-progress-track"><div class="vc-progress-fill" id="wizPrepFill" style="width:${prepPct ?? 35}%"></div></div>` : ''}
        </div>
        ${statusMsg ? `<div class="wiz-banner${statusKind === 'err' ? ' is-err' : statusKind === 'warn' ? ' is-warn' : ' is-ok'}" style="padding:6px 10px;font-size:11.5px;">${isAr ? formatBidiTokens(statusMsg) : esc(statusMsg)}</div>` : ''}
      </div>
      <div class="wiz-footer" style="align-items:center;">
        <button type="button" class="vc-btn vc-btn-ghost" id="wizBack5" ${busy || prepBusy ? 'disabled' : ''}>${ICON_ARROW_LEFT}<span>${isAr ? 'رجوع' : 'Back'}</span></button>
        <div style="display:flex;flex-direction:column;align-items:flex-end;gap:3px;">
          <button type="button" class="vc-btn vc-btn-play vc-btn-lg" id="wizLaunchNowBtn" ${busy || prepBusy ? 'disabled' : ''}>${busy || prepBusy ? `<span>${isAr ? 'جارٍ التجهيز…' : 'Preparing…'}</span>` : `${ICON_PLAY}<span>${isAr ? 'إنهاء وفتح المشغّل' : 'Finish & Open Launcher'}</span>`}</button>
          <span style="font-size:11px;color:#94a3b8;">${isAr ? 'يُكمل الإعداد ويفتح مشغّل دكّان' : 'Completes setup & opens DukkanGames Launcher'}</span>
        </div>
      </div>
    `
  }

  const patchStep4Presets = () => {
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-tier]').forEach((btn) => {
      const id = btn.dataset.wizTier
      const active = id === selectedTier
      btn.classList.toggle('is-active', active)
      btn.setAttribute('aria-pressed', active ? 'true' : 'false')
      const recBadge = btn.querySelector<HTMLElement>('[data-wiz-rec]')
      if (recBadge) recBadge.style.display = id === recommendedTier ? '' : 'none'
    })
    const warnEl = container.querySelector<HTMLElement>('#wizHighEndWarn')
    if (warnEl) {
      const detectedVramGib = hw?.vramBytes ? hw.vramBytes / 1024 ** 3 : null
      const reqVram = resolvePresetRecommendedVram(selectedTier, lmbPresets)
      const showWarn = detectedVramGib !== null && reqVram !== null && reqVram > detectedVramGib + 0.5
      warnEl.hidden = !showWarn
      const bodyEl = container.querySelector<HTMLElement>('#wizHighEndWarnBody')
      if (bodyEl && showWarn && detectedVramGib !== null && reqVram !== null) {
        bodyEl.innerHTML = tHtml('ovh.prefs.prefsVramWarningBody', {
          presetVram: `${reqVram} GB`,
          gpuVram: `${detectedVramGib.toFixed(1)} GB`,
        })
      }
      const useRecBtn = container.querySelector<HTMLButtonElement>('#wizUseRecPresetBtn')
      if (useRecBtn) useRecBtn.hidden = selectedTier === recommendedTier
    }
  }

  const patchStepStatus = () => {
    const doneFlags = [step > 1 || langConfirmed, pcCheckDone, activationValid, dlDone, prepDone]
    container.querySelectorAll<HTMLLIElement>('.wiz-step-list .wiz-step-item').forEach((li, idx) => {
      const n = idx + 1
      const locked = !canVisitStep(n)
      const isDone = doneFlags[idx] && !locked
      li.classList.toggle('is-active', n === step)
      li.classList.toggle('is-done', isDone)
      li.classList.toggle('is-locked', locked)
      const dot = li.querySelector<HTMLElement>('.wiz-step-dot')
      if (dot) dot.textContent = isDone ? '✓' : String(n)
      const btn = li.querySelector<HTMLButtonElement>('[data-wiz-goto]')
      if (btn) btn.disabled = locked || busy || prepBusy
    })
    const langBtn = container.querySelector<HTMLButtonElement>('#wizLangBtn')
    if (langBtn) {
      const langLocked = dlRunning || prepBusy
      langBtn.disabled = langLocked
      langBtn.setAttribute('aria-disabled', langLocked ? 'true' : 'false')
    }
  }

  const render = () => {
    if (disposed) return
    const isAr = getLang() === 'ar'
    const isMuted = document.documentElement.dataset.audioMuted === 'true'
    const steps = isAr
      ? ['اللغة', 'فحص الجهاز والقرص', 'رمز التفعيل', 'التحميل والتجهيز', 'التفضيلات والإنهاء']
      : ['Language', 'PC Check & Drive', 'Activation Code', 'Download & Ready', 'Preferences & Finish']

    container.innerHTML = `
      <div class="wiz-shell" dir="${isAr ? 'rtl' : 'ltr'}">
        <header class="wiz-topbar" data-tauri-drag-region>
          <div style="display:flex;align-items:center;gap:9px;" data-tauri-drag-region>
            <img src="${logoUrl}" alt="" style="width:20px;height:20px;border-radius:5px;" aria-hidden="true" />
            <strong style="font-size:13px;" data-tauri-drag-region>${isAr ? 'معالج إعداد دكّان الألعاب' : 'DukkanGames First-Time Setup'}</strong>
            <span class="vc-badge vc-badge-muted">${bdi('v3.1.0')}</span>
          </div>
          <div style="display:flex;align-items:center;gap:6px;">
            ${existingGameDetected && activationValid ? `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizSkipBtn" ${busy || prepBusy ? 'disabled' : ''}>${isAr ? 'تخطي للمشغّل' : 'Skip to Launcher'}</button>` : ''}
            <button type="button" class="vc-audio-btn${isMuted ? ' is-muted' : ''}" id="btnAudioToggle" aria-pressed="${isMuted ? 'true' : 'false'}" title="${esc(isMuted ? (isAr ? 'تشغيل موسيقى المشغّل' : 'Unmute launcher music') : (isAr ? 'كتم موسيقى المشغّل' : 'Mute launcher music'))}">
              <span data-audio-on${isMuted ? ' hidden' : ''}>${ICON_AUDIO_ON}</span>
              <span data-audio-off${isMuted ? '' : ' hidden'}>${ICON_AUDIO_OFF}</span>
            </button>
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizLangBtn" ${dlRunning || prepBusy ? 'disabled aria-disabled="true"' : 'aria-disabled="false"'}>${isAr ? 'English' : 'العربية'}</button>
            <div class="win-controls">
              <button type="button" class="win-btn" id="wizMinBtn" aria-label="${isAr ? 'تصغير' : 'Minimize'}">${ICON_MIN}</button>
              <button type="button" class="win-btn close" id="wizCloseBtn" aria-label="${isAr ? 'إغلاق' : 'Close'}">${ICON_CLOSE}</button>
            </div>
          </div>
        </header>

        <div class="wiz-body">
          <aside class="wiz-rail">
            <img class="wiz-rail-bg" src="${heroUrl}" alt="" aria-hidden="true" />
            <div class="wiz-rail-scrim" aria-hidden="true"></div>
            <div class="wiz-rail-inner">
              <div>
                <span class="vc-badge vc-badge-accent">${bdi('GRAND THEFT AUTO VI')}</span>
                <h2 style="margin:10px 0 4px;font-size:20px;font-weight:800;">${isAr ? 'أهلاً بك في دكّان' : 'Welcome to Dukkan'}</h2>
                <p style="margin:0;font-size:12.5px;color:#cbd5e1;line-height:1.45;">${isAr ? '5 خطوات سهلة وتصبح اللعبة جاهزة للعب بأفضل أداء.' : '5 quick steps and GTA VI is ready at peak performance.'}</p>
              </div>
              <ol class="wiz-step-list">
                ${steps
                  .map((label, idx) => {
                    const n = idx + 1
                    const locked = !canVisitStep(n)
                    const isDone = [step > 1 || langConfirmed, pcCheckDone, activationValid, dlDone, prepDone][idx] && !locked
                    const cls = `${n === step ? ' is-active' : ''}${isDone ? ' is-done' : ''}${locked ? ' is-locked' : ''}`
                    return `<li class="wiz-step-item${cls}">
                      <button type="button" data-wiz-goto="${n}" ${locked || busy || prepBusy ? 'disabled' : ''} style="all:unset;cursor:${locked || busy || prepBusy ? 'not-allowed' : 'pointer'};display:flex;align-items:center;gap:10px;width:100%;color:inherit;" aria-current="${n === step ? 'step' : 'false'}">
                        <span class="wiz-step-dot">${isDone ? '✓' : n}</span>
                        <span>${esc(label)}</span>
                      </button>
                    </li>`
                  })
                  .join('')}
              </ol>
              <div class="wiz-rail-footer">
                <button type="button" class="vc-guide-link" id="btnGuideHeader" title="${esc(isAr ? 'دليل التشغيل الكامل' : 'Open Launcher Guide')}" style="justify-content:center;">dukkangames.com/launcher-guide ↗</button>
                <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="wizRailWaBtn">${isAr ? 'دعم واتساب المباشر' : 'WhatsApp Support'}</button>
              </div>
            </div>
          </aside>

          <main class="wiz-stage">${renderStepContent(isAr)}</main>
        </div>
      </div>
    `

    container.querySelector('#wizMinBtn')?.addEventListener('click', () => void getWin()?.minimize())
    container.querySelector('#wizCloseBtn')?.addEventListener('click', () => void getWin()?.close())
    container.querySelector('#wizSkipBtn')?.addEventListener('click', () => void finishOnboarding(false))
    container.querySelector('#btnAudioToggle')?.addEventListener('click', () => {
      window.dispatchEvent(new CustomEvent('dukkan:toggle-audio'))
    })
    container.querySelector('#btnGuideHeader')?.addEventListener('click', () => {
      void invoke('open_link', { name: 'guide' })
        .catch(() => invoke('open_link', { name: 'dukkan-support' }))
        .catch(() => invoke('open_external_url', { url: GUIDE_URL }))
        .catch(() => undefined)
    })
    container.querySelector('#wizRailWaBtn')?.addEventListener('click', () => void invoke('open_whatsapp_reset', { codePrefix: null }).catch(() => undefined))
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-goto]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const n = Number(btn.dataset.wizGoto)
        if (Number.isFinite(n)) void goToStep(n)
      })
    })
    container.querySelector('#wizLangBtn')?.addEventListener('click', async () => {
      if (dlRunning || prepBusy) return
      const next = isAr ? 'en' : 'ar'
      savedWizardStep = step
      try {
        await invoke('set_language', { language: next })
        setLang(next)
        ctx.refreshLang()
      } catch (err) {
        savedWizardStep = null
        statusKind = 'err'
        statusMsg = isAr ? `تعذر تغيير اللغة: ${String(err)}` : `Could not change language: ${String(err)}`
        if (!disposed) render()
      }
    })

    // Step 1 handlers (Language)
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-pick-lang]').forEach((btn) => {
      btn.addEventListener('click', async () => {
        if (dlRunning || prepBusy || busy || langSwitching) return
        const next = btn.dataset.wizPickLang === 'ar' ? 'ar' : 'en'
        if (next === getLang()) return
        langSwitching = true
        savedWizardStep = 1
        try {
          await invoke('set_language', { language: next })
          setLang(next)
          ctx.refreshLang()
        } catch (err) {
          savedWizardStep = null
          statusKind = 'err'
          statusMsg = isAr ? `تعذر تغيير اللغة: ${String(err)}` : `Could not change language: ${String(err)}`
          if (!disposed) render()
        } finally {
          langSwitching = false
        }
      })
    })
    container.querySelector('#wizNext1')?.addEventListener('click', () => void goToStep(2))

    // Step 2 handlers (PC Check & Drive)
    container.querySelector('#wizInstallVcBtn')?.addEventListener('click', async () => {
      try {
        const vcRes = await invoke<VcppInstallResult>('install_vcpp_runtime')
        if (vcRes.cancelled) {
          statusKind = 'err'
          statusMsg = isAr ? vcRes.messageAr : vcRes.messageEn
        } else if (!vcRes.ok) {
          statusKind = 'err'
          statusMsg = isAr ? vcRes.messageAr : vcRes.messageEn
        } else {
          statusKind = 'ok'
          statusMsg = isAr ? vcRes.messageAr : vcRes.messageEn
        }
        void refreshPreflight(targetGameDir)
      } catch (err) {
        statusKind = 'err'
        statusMsg = String(err)
      }
      if (!disposed) render()
    })
    container.querySelector('#wizVerifyExistingBtn')?.addEventListener('click', () => void verifyExistingFolderAtTarget())
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-drive]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const root = btn.dataset.wizDrive
        if (root) void selectDriveRoot(root)
      })
    })
    container.querySelector('#wizBrowseBtn')?.addEventListener('click', async () => {
      try {
        const picked = await open({ directory: true, multiple: false })
        if (typeof picked === 'string' && picked) {
          void selectDriveRoot(picked)
        }
      } catch {
        // Cancelled
      }
    })
    container.querySelector('#wizBack2')?.addEventListener('click', () => void goToStep(1))
    container.querySelector('#wizNext2')?.addEventListener('click', () => void goToStep(3))

    // Step 3 handlers (Activation Code)
    const submitActivation = async () => {
      if (busy) return
      const code = codeDraft.trim()
      if (!code) {
        statusKind = 'err'
        statusMsg = isAr ? 'أدخل رمز التفعيل أولاً.' : 'Please enter your activation code.'
        render()
        return
      }
      busy = true
      statusMsg = ''
      render()
      try {
        const res = await invoke<PortActivationResult>('activate_code', { code })
        if (res?.ok) {
          activationValid = true
          showAltCodeInput = false
          statusKind = 'ok'
          statusMsg = isAr ? res.messageAr || 'تم التفعيل بنجاح!' : res.messageEn || 'Activated!'
          step = 4
        } else {
          statusKind = 'err'
          statusMsg = isAr ? res.messageAr || 'تعذر تفعيل الرمز.' : res.messageEn || 'Activation failed.'
        }
      } catch (err) {
        statusKind = 'err'
        statusMsg = String(err)
      } finally {
        busy = false
        if (!disposed) render()
      }
    }

    const codeInput = container.querySelector<HTMLInputElement>('#wizCodeInput')
    codeInput?.addEventListener('input', () => {
      codeDraft = codeInput.value
    })
    codeInput?.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !busy) {
        e.preventDefault()
        void submitActivation()
      }
    })
    container.querySelector('#wizToggleAltCode')?.addEventListener('click', () => {
      showAltCodeInput = !showAltCodeInput
      render()
    })
    container.querySelector('#wizPasteBtn')?.addEventListener('click', async () => {
      if (busy) return
      try {
        const res = await invoke<{ ok: boolean; text?: string | null }>('read_clipboard_text')
        if (res?.text) {
          codeDraft = res.text.trim()
          render()
        }
      } catch {
        // Ignore clipboard errors
      }
    })
    container.querySelector('#wizBuyBtn')?.addEventListener('click', () => void invoke('open_external_url', { url: BUY_CODE_URL }).catch(() => undefined))
    container.querySelector('#wizWaBtn')?.addEventListener('click', () => void invoke('open_whatsapp_reset', { codePrefix: codeDraft.slice(0, 8) || null }).catch(() => undefined))
    container.querySelector('#wizBack3')?.addEventListener('click', () => void goToStep(2))
    container.querySelector('#wizNext3')?.addEventListener('click', () => void goToStep(4))
    container.querySelector('#wizActivateBtn')?.addEventListener('click', () => void submitActivation())

    // Step 4 handlers (Download & Ready)
    const startGameDownload = async () => {
      if (dlRunning || !targetGameDir) return
      redlConfirmStep = 0
      showPauseBackConfirm = false
      pendingNavStep = null
      dlRunning = true
      dlPausePending = false
      statusMsg = ''
      runtimeStatusMsg = ''
      render()
      try {
        await commitTargetGameDir(targetGameDir)
        const outcome = await invoke<DownloadOutcome>('start_game_download', {
          manifestUrl: MANIFEST_URL,
          targetDir: targetGameDir,
          mode: 'full',
        })
        if (outcome.status === 'completed' || outcome.status === 'selective_completed') {
          dlDone = true
          await commitTargetGameDir(targetGameDir)
          statusKind = 'ok'
          statusMsg = isAr ? outcome.messageAr || 'اكتمل تحميل ملفات اللعبة!' : outcome.messageEn || 'Game files downloaded and verified!'
          runtimeStatusMsg = isAr ? 'جارٍ تثبيت حزم DLSS وXeSS وStreamline تلقائياً…' : 'Installing DLSS, XeSS & Streamline runtimes…'
          render()
          try {
            const installed = await invoke<Package[]>('install_runtimes', { larpExe: ctx.config.paths.larpExe, id: null })
            runtimes = installed
            const missing = installed.filter((r) => !r.optional && r.status !== 'Verified')
            if (missing.length > 0) {
              runtimeStatusMsg = isAr
                ? `تنبيه: لم يكتمل التحقق من ${missing.length} حزم — يمكنك إكمالها في الخطوة التالية.`
                : `${missing.length} runtime pack(s) still need verification — Step 5 will finish them.`
            } else {
              runtimeStatusMsg = isAr ? 'حزم الرسوميات وتوليد الإطارات جاهزة!' : 'DLSS, XeSS & Streamline runtimes ready!'
            }
          } catch {
            runtimeStatusMsg = isAr ? 'يمكنك تثبيت حزم الرسوميات في الخطوة التالية.' : 'Runtimes will be installed in the next step.'
          }
        } else {
          dlDone = false
          statusKind = dlPausePending ? 'info' : 'err'
          statusMsg = isAr
            ? outcome.messageAr || (dlPausePending ? 'تم إيقاف التحميل مؤقتاً.' : 'لم يكتمل التحميل.')
            : outcome.messageEn || (dlPausePending ? 'Download paused.' : 'Download did not complete.')
        }
      } catch (err) {
        statusKind = 'err'
        statusMsg = String(err)
      } finally {
        dlRunning = false
        dlPausePending = false
        const navTarget = pendingNavStep
        pendingNavStep = null
        showPauseBackConfirm = false
        if (navTarget !== null && !disposed && canVisitStep(navTarget)) {
          step = navTarget
        }
        if (!disposed) render()
      }
    }

    const runVerifyFiles = async () => {
      if (dlRunning || busy || !targetGameDir) return
      busy = true
      redlConfirmStep = 0
      statusMsg = ''
      render()
      try {
        const rep = await invoke<VerifyRepairReport>('verify_or_repair_data', {
          manifestUrl: MANIFEST_URL,
          targetDir: targetGameDir,
          refetchMissing: true,
        })
        if (rep.cancelled) {
          statusKind = 'info'
          statusMsg = isAr ? rep.messageAr || 'تم إلغاء الفحص.' : rep.messageEn || 'Verification cancelled.'
        } else if (rep.ok) {
          dlDone = true
          await commitTargetGameDir(targetGameDir)
          statusKind = 'ok'
          statusMsg = isAr ? rep.messageAr || 'جميع الملفات سليمة!' : rep.messageEn || 'All game files verified!'
        } else {
          statusKind = 'err'
          statusMsg = isAr ? rep.messageAr || 'توجد ملفات ناقصة أو تالفة.' : rep.messageEn || 'Some files need repair.'
        }
      } catch (err) {
        statusKind = 'err'
        statusMsg = String(err)
      } finally {
        busy = false
        if (!disposed) render()
      }
    }

    container.querySelector('#wizStartDl')?.addEventListener('click', () => void startGameDownload())
    container.querySelector('#wizVerifyFilesBtn')?.addEventListener('click', () => void runVerifyFiles())
    container.querySelector('#wizRedlBtn')?.addEventListener('click', () => {
      if (dlRunning) return
      redlConfirmStep = 1
      render()
    })
    container.querySelector('#wizRedlConfirm1')?.addEventListener('click', () => {
      redlConfirmStep = 2
      render()
    })
    container.querySelector('#wizRedlConfirm2')?.addEventListener('click', () => void startGameDownload())
    container.querySelector('#wizRedlCancel')?.addEventListener('click', () => {
      redlConfirmStep = 0
      render()
    })
    container.querySelector('#wizPauseDl')?.addEventListener('click', () => {
      if (dlPausePending) return
      dlPausePending = true
      render()
      void invoke('cancel_game_download').catch(() => undefined)
    })
    container.querySelector('#wizConfirmPauseBack')?.addEventListener('click', () => {
      showPauseBackConfirm = false
      dlPausePending = true
      render()
      void invoke('cancel_game_download').catch(() => undefined)
    })
    container.querySelector('#wizCancelPauseBack')?.addEventListener('click', () => {
      showPauseBackConfirm = false
      pendingNavStep = null
      render()
    })
    container.querySelector('#wizBack4')?.addEventListener('click', () => void goToStep(3))
    container.querySelector('#wizNext4')?.addEventListener('click', () => void goToStep(5))

    // Step 5 handlers (Preferences & Finish)
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-glang]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = btn.dataset.wizGlang as ArabicMode | undefined
        if (!mode || mode === gameLangMode || busy || prepBusy) return
        gameLangMode = mode
        render()
      })
    })
    container.querySelector<HTMLSelectElement>('#wizArabicFont')?.addEventListener('change', (ev) => {
      const val = (ev.currentTarget as HTMLSelectElement).value as ArabicFont
      if (val) arabicFont = val
    })
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-input]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = btn.dataset.wizInput as InputMode | undefined
        if (!mode || mode === inputMode || busy || prepBusy) return
        inputMode = mode
        render()
      })
    })
    container.querySelectorAll<HTMLButtonElement>('[data-wiz-tier]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const id = btn.dataset.wizTier as Exclude<LmbPresetId, 'custom'> | undefined
        if (id && id !== selectedTier) {
          selectedTier = id
          patchStep4Presets()
        }
      })
    })
    container.querySelector('#wizUseRecPresetBtn')?.addEventListener('click', () => {
      if (selectedTier !== recommendedTier) {
        selectedTier = recommendedTier
        patchStep4Presets()
      }
    })
    container.querySelector<HTMLInputElement>('#wizOptOptimize')?.addEventListener('change', (e) => {
      optOptimize = (e.currentTarget as HTMLInputElement).checked
    })
    container.querySelector<HTMLInputElement>('#wizOptSteam')?.addEventListener('change', (e) => {
      optSteam = (e.currentTarget as HTMLInputElement).checked
    })
    container.querySelector('#wizPrepAllBtn')?.addEventListener('click', () => void prepareEverything())
    container.querySelector('#wizBack5')?.addEventListener('click', () => void goToStep(4))
    container.querySelector('#wizLaunchNowBtn')?.addEventListener('click', () => void finishOnboarding(true))
  }

  render()

  void (async () => {
    try {
      const fn = await listen<DownloadProgress>('game-download-progress', (ev) => {
        if (disposed) return
        dlProgress = ev.payload
        patchDlProgressInPlace()
      })
      if (disposed) fn()
      else unlistenProgress = fn
    } catch {
      // Browser preview fallback
    }

    try {
      const fn = await listen<RuntimeProgress>('runtime-progress', (ev) => {
        if (disposed || !ev.payload) return
        prepMsg = ev.payload.message || ev.payload.id
        prepPct =
          ev.payload.total && ev.payload.total > 0
            ? Math.min(100, Math.round((ev.payload.bytes / ev.payload.total) * 100))
            : null
        if (prepBusy) patchPrepInPlace()
      })
      if (disposed) fn()
      else unlistenRt = fn
    } catch {
      // Browser preview fallback
    }

    try {
      const fn = await listen<{ stage?: string; bytes?: number; done?: number; total?: number; message?: string }>('engine-install-progress', (ev) => {
        if (disposed || !ev.payload) return
        prepMsg = ev.payload.message || ev.payload.stage || ''
        const done = typeof ev.payload.bytes === 'number' ? ev.payload.bytes : ev.payload.done
        if (ev.payload.total && ev.payload.total > 0 && typeof done === 'number') {
          prepPct = Math.min(100, Math.round((done / ev.payload.total) * 100))
        }
        if (prepBusy) patchPrepInPlace()
      })
      if (disposed) fn()
      else unlistenEngine = fn
    } catch {
      // Browser preview fallback
    }

    if (!existingGameDetected) {
      const foundGame = await invoke<string | null>('auto_find_game_dir').catch(() => null)
      if (disposed) return
      if (foundGame) {
        existingGameDetected = true
        dlDone = true
        pcCheckDone = true
        targetGameDir = foundGame
        ctx.setConfig({ ...ctx.config, paths: { ...ctx.config.paths, gameDir: foundGame } })
        await ctx.saveConfig().catch(() => undefined)
      }
    }

    try {
      const act = await invoke<ActivationStatus>('activation_status')
      activationValid = Boolean(act?.valid)
      showAltCodeInput = !activationValid
    } catch {
      // Optional
    }

    const pendingSavedStep = savedWizardStep
    if (pendingSavedStep !== null && pendingSavedStep >= 1 && pendingSavedStep <= 5) {
      step = pendingSavedStep
      if (step > 1) {
        langConfirmed = true
        savedStepFallbackWarn = false
      } else if (savedStepFallbackWarn) {
        statusKind = 'warn'
        statusMsg = tText('ovh.wizard.stepFallbackWarn')
      }
      savedWizardStep = null
    } else if (pendingSavedStep === null && activationValid && existingGameDetected) {
      langConfirmed = true
      dlDone = true
      pcCheckDone = true
      savedStepFallbackWarn = false
      step = 5
    } else if (pendingSavedStep === null) {
      savedStepFallbackWarn = false
      step = 1
    }

    try {
      const preview = await invoke<ManifestPreview>('fetch_manifest_info', { manifestUrl: MANIFEST_URL })
      if (preview?.totalBytes && preview.totalBytes > 0) {
        manifestTotalBytes = preview.totalBytes
      }
    } catch {
      manifestTotalBytes = FALLBACK_REQUIRED_BYTES
    }

    try {
      drives = await invoke<DriveInfo[]>('list_drives', { requiredBytes: manifestTotalBytes })
      if (targetGameDir) {
        matchSelectedRootFromDir(targetGameDir)
        const layout = await invoke<{ gameDir?: string; engineDir?: string; cacheDir?: string }>('derive_target_layout', { selectedPath: targetGameDir }).catch(() => null)
        if (layout) {
          targetEngineDir = layout.engineDir ?? ''
          targetCacheDir = layout.cacheDir ?? ''
        }
      }
      if (!targetGameDir) {
        const preferred =
          drives.find((d) => d.recommended) ??
          drives.find((d) => deriveDriveKind(d) === 'ssd' && d.enoughSpace) ??
          drives.find((d) => deriveDriveKind(d) === 'ssd') ??
          drives[0]
        if (preferred) {
          const root = preferred.rootPath || preferred.letter
          selectedRoot = root
          const layout = await invoke<{ gameDir?: string; engineDir?: string; cacheDir?: string }>('derive_target_layout', { selectedPath: root }).catch(() => null)
          targetGameDir = layout?.gameDir ?? root
          targetEngineDir = layout?.engineDir ?? ''
          targetCacheDir = layout?.cacheDir ?? ''
        }
      }
    } catch {
      // Optional
    }

    if (pendingSavedStep !== null && pendingSavedStep > 1) {
      if (targetGameDir && !existingGameDetected && !verifiedExistingOnHdd) {
        await refreshPreflight(targetGameDir)
      }
      if (canVisitStep(pendingSavedStep)) {
        step = pendingSavedStep
      } else {
        step = 1
        langConfirmed = false
        statusKind = 'warn'
        statusMsg = tText('ovh.wizard.stepFallbackWarn')
        savedStepFallbackWarn = true
      }
      savedWizardStep = null
    }
    if (step === 2 && targetGameDir && !preflight) {
      void refreshPreflight(targetGameDir)
    }

    try {
      hw = await invoke<Hardware>('hardware_info')
    } catch {
      // Optional
    }

    try {
      const summary = await invoke<UpgraderPrefsSummaryLike>('get_upgrader_prefs_summary').catch(() => null)
      if (summary) hasBindingsIni = Boolean(summary.hasBindingsIni)
    } catch {
      // Optional
    }

    try {
      const lmb = await invoke<LmbStateDto>('lmb_get_state')
      existingLmb = Boolean(lmb?.exists)
      if (Array.isArray(lmb?.presets)) lmbPresets = lmb.presets as LmbPresetWithVram[]
      const recId = normalizeTierId(lmb?.recommendedPreset)
      if (recId) recommendedTier = recId
      const activeRaw = (lmb?.activePreset ?? '').trim().toLowerCase()
      const activeId = existingLmb ? normalizeTierId(lmb?.activePreset) : null
      const streamBudget = Number(lmb?.values?.['graphics.stream_budget'] ?? lmb?.values?.stream_budget ?? '')
      const isLowVram = Boolean(hw?.vramBytes && hw.vramBytes <= 7 * 1024 ** 3) || recommendedTier === 'ultra_low_6gb'
      lmbHighStreamBudget = existingLmb && isLowVram && Number.isFinite(streamBudget) && streamBudget > 2560
      const presetMismatch =
        existingLmb &&
        ((activeRaw !== '' && activeRaw !== recommendedTier) ||
          activeId !== recommendedTier ||
          lmbHighStreamBudget)
      if (existingLmb) {
        optOptimize = presetMismatch
        lmbMismatchHint = presetMismatch
        selectedTier = presetMismatch ? recommendedTier : (activeId ?? recommendedTier)
      } else {
        optOptimize = true
        lmbMismatchHint = false
        selectedTier = recommendedTier
      }
      if (step === 5 && !disposed) {
        patchStep4Presets()
        patchStepStatus()
      }
    } catch {
      // Optional fallback to low_spec_8gb
    }

    try {
      steam = await invoke<SteamStatus>('steam_status')
    } catch {
      // Optional
    }

    try {
      runtimes = await invoke<Package[]>('runtime_status', { larpExe: ctx.config.paths.larpExe })
    } catch {
      // Optional
    }

    if (!disposed) render()
  })()

  return () => {
    disposed = true
    if (unlistenProgress) {
      unlistenProgress()
      unlistenProgress = null
    }
    if (unlistenRt) {
      unlistenRt()
      unlistenRt = null
    }
    if (unlistenEngine) {
      unlistenEngine()
      unlistenEngine = null
    }
  }
}

const PREFS_FONTS: Array<{ id: ArabicFont; en: string; ar: string }> = [
  { id: 'ibm_plex', en: 'IBM Plex Sans Arabic', ar: 'IBM Plex Sans Arabic' },
  { id: 'thmanyah_sans', en: 'Thmanyah Sans', ar: 'ثمانية سانس' },
  { id: 'thmanyah_serif', en: 'Thmanyah Serif', ar: 'ثمانية سيريف' },
  { id: 'tahoma', en: 'Tahoma', ar: 'Tahoma' },
]

export function mountFirstUpdatePrefsSheet(
  container: HTMLElement,
  ctx: ShellViewContext,
  summary: UpgraderPrefsSummaryLike,
  onDone: () => void,
): () => void {
  let disposed = false
  let saving = false
  let errorMsg = ''

  const recId = normalizeTierId(summary.recommendedPresetId) ?? 'low_spec_8gb'
  let recommendedPreset: Exclude<LmbPresetId, 'custom'> = recId
  let selectedPreset: Exclude<LmbPresetId, 'custom'> = recId
  let initialActivePreset: string = ''
  let userChangedPreset = false
  let langSwitching = false
  let presets: LmbPresetWithVram[] = []

  let gameLangMode: ArabicMode = ctx.config.arabicMode ?? 'off'
  let arabicFont: ArabicFont = ctx.config.arabicFont ?? 'ibm_plex'
  const rawInput = ctx.config.launch.inputMode
  let inputMode: InputMode =
    rawInput === 'playstation' || rawInput === 'xbox' || rawInput === 'mnk' ? rawInput : 'mnk'

  const overlay = document.createElement('div')
  overlay.className = 'v31-prefs-backdrop'
  overlay.setAttribute('role', 'dialog')
  overlay.setAttribute('aria-modal', 'true')
  overlay.setAttribute('aria-labelledby', 'v31PrefsTitle')
  container.appendChild(overlay)

  const getVramWarningHtml = (): string => {
    const gpuVram =
      typeof summary.gpuVramGib === 'number' && Number.isFinite(summary.gpuVramGib)
        ? summary.gpuVramGib
        : null
    const reqVram = resolvePresetRecommendedVram(selectedPreset, presets)
    if (gpuVram === null || reqVram === null || reqVram <= gpuVram + 0.5) return ''
    return `
      <div class="v31-vram-warn wiz-banner is-warn" role="alert">
        <div class="v31-vram-warn-text">
          <strong>${esc(tText('ovh.prefs.prefsVramWarningTitle'))}</strong>
          <span>${tHtml('ovh.prefs.prefsVramWarningBody', {
            presetVram: `${reqVram} GB`,
            gpuVram: `${gpuVram.toFixed(1)} GB`,
          })}</span>
        </div>
        ${
          selectedPreset !== recommendedPreset
            ? `<button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="v31PrefsUseRec">${esc(tText('ovh.prefs.prefsPickRecommended'))}</button>`
            : ''
        }
      </div>
    `
  }

  const render = () => {
    if (disposed) return
    const isAr = getLang() === 'ar'
    overlay.dir = isAr ? 'rtl' : 'ltr'
    const rollbackAvail = Boolean(summary.rollback?.available)
    const rollbackVer =
      typeof summary.rollback?.sourceVersion === 'string' && summary.rollback.sourceVersion
        ? summary.rollback.sourceVersion
        : null
    const safeCount = Math.max(0, Math.floor(Number(summary.saveFileCount) || 0))

    overlay.innerHTML = `
      <div class="v31-prefs-sheet" dir="${isAr ? 'rtl' : 'ltr'}">
        <header class="v31-prefs-header">
          <div>
            <span class="vc-badge vc-badge-accent">${bdi('v3.1.0')}</span>
            <h2 id="v31PrefsTitle" class="v31-prefs-title">${esc(tText('ovh.prefs.prefsSheetTitle'))}</h2>
            <p class="v31-prefs-subtitle">${tHtml('ovh.prefs.prefsSheetSubtitle')}</p>
          </div>
          <div class="v31-prefs-head-actions">
            <button type="button" class="vc-btn vc-btn-ghost vc-btn-sm" id="v31PrefsLangBtn" ${saving ? 'disabled' : ''}>${isAr ? 'English' : 'العربية'}</button>
          </div>
        </header>

        <section class="v31-prefs-safe-card" aria-label="${esc(tText('ovh.prefs.prefsSafeTitle'))}">
          <strong class="v31-prefs-safe-title">${esc(tText('ovh.prefs.prefsSafeTitle'))}</strong>
          <ul class="v31-prefs-safe-list">
            <li>
              <span class="vc-badge vc-badge-ok" aria-hidden="true">✓</span>
              <span>${tHtml('ovh.prefs.prefsSavesKept', { count: String(safeCount) })}</span>
            </li>
            <li>
              <span class="vc-badge ${summary.hasBindingsIni ? 'vc-badge-ok' : 'vc-badge-muted'}" aria-hidden="true">${summary.hasBindingsIni ? '✓' : '•'}</span>
              <span>${summary.hasBindingsIni ? esc(tText('ovh.prefs.prefsBindingsKept')) : esc(tText('ovh.prefs.prefsBindingsNone'))}</span>
            </li>
            ${
              rollbackAvail
                ? `<li>
                    <span class="vc-badge vc-badge-accent" aria-hidden="true">↺</span>
                    <span>${esc(tText('ovh.prefs.prefsRollbackNotice'))}${rollbackVer ? ` (${bdi(rollbackVer)})` : ''}</span>
                  </li>`
                : ''
            }
          </ul>
        </section>

        <section class="v31-prefs-section">
          <div class="v31-prefs-section-head">
            <strong>${esc(tText('ovh.prefs.prefsPreset'))}</strong>
            ${
              typeof summary.gpuVramGib === 'number' && Number.isFinite(summary.gpuVramGib)
                ? `<span class="v31-prefs-meta">${bdi(`VRAM ${summary.gpuVramGib.toFixed(1)} GB`)}</span>`
                : ''
            }
          </div>
          <div class="v31-prefs-preset-grid wiz-tier-grid">
            ${TIERS.map((tier) => {
              const isRec = recommendedPreset === tier.id
              const active = selectedPreset === tier.id
              const titleHtml = tier.memTag
                ? `${esc(isAr ? tier.ar : tier.en)} ${bdi(tier.memTag)}`
                : esc(isAr ? tier.ar : tier.en)
              return `<button type="button" class="wiz-tier-card${active ? ' is-active' : ''}" data-v31-preset="${tier.id}" aria-pressed="${active ? 'true' : 'false'}" ${saving ? 'disabled' : ''}>
                ${isRec ? `<span class="vc-badge vc-badge-ok v31-prefs-rec-badge">★ ${isAr ? 'الأنسب' : 'Best Fit'}</span>` : ''}
                <strong>${titleHtml}</strong>
                <small>${isAr ? formatBidiTokens(tier.descAr) : esc(tier.descEn)}</small>
              </button>`
            }).join('')}
          </div>
          <div id="v31PrefsVramWarn">${getVramWarningHtml()}</div>
        </section>

        <div class="v31-prefs-row">
          <section class="v31-prefs-section">
            <strong class="v31-prefs-label">${esc(tText('ovh.prefs.prefsGameLang'))}</strong>
            <div class="v31-prefs-pills" role="group" aria-label="${esc(tText('ovh.prefs.prefsGameLang'))}">
              ${(
                [
                  { id: 'off', en: 'English', ar: 'English' },
                  { id: 'subtitles', en: 'AR Subtitles', ar: 'ترجمة عربية' },
                  { id: 'full', en: 'AR Full', ar: 'تعريب كامل' },
                ] as Array<{ id: ArabicMode; en: string; ar: string }>
              )
                .map(
                  (opt) =>
                    `<button type="button" class="v31-prefs-pill${gameLangMode === opt.id ? ' is-active' : ''}" data-v31-lang="${opt.id}" aria-pressed="${gameLangMode === opt.id ? 'true' : 'false'}" ${saving ? 'disabled' : ''}>${esc(isAr ? opt.ar : opt.en)}</button>`,
                )
                .join('')}
            </div>
            ${
              gameLangMode !== 'off'
                ? `<div class="v31-prefs-font-row">
                    <label for="v31PrefsFont" class="v31-prefs-label">${esc(tText('ovh.prefs.prefsFont'))}</label>
                    <select id="v31PrefsFont" class="v31-prefs-select" ${saving ? 'disabled' : ''}>
                      ${PREFS_FONTS.map(
                        (f) =>
                          `<option value="${f.id}"${arabicFont === f.id ? ' selected' : ''}>${esc(isAr ? f.ar : f.en)}</option>`,
                      ).join('')}
                    </select>
                  </div>`
                : ''
            }
          </section>

          <section class="v31-prefs-section">
            <strong class="v31-prefs-label">${esc(tText('ovh.prefs.prefsInput'))}</strong>
            <div class="v31-prefs-pills" role="group" aria-label="${esc(tText('ovh.prefs.prefsInput'))}">
              ${(
                [
                  { id: 'mnk', en: 'Keyboard & Mouse', ar: 'كيبورد وماوس' },
                  { id: 'playstation', en: 'PlayStation', ar: 'PlayStation' },
                  { id: 'xbox', en: 'Xbox', ar: 'Xbox' },
                ] as Array<{ id: InputMode; en: string; ar: string }>
              )
                .map(
                  (opt) =>
                    `<button type="button" class="v31-prefs-pill${inputMode === opt.id ? ' is-active' : ''}" data-v31-input="${opt.id}" aria-pressed="${inputMode === opt.id ? 'true' : 'false'}" ${saving ? 'disabled' : ''}>${esc(isAr ? opt.ar : opt.en)}</button>`,
                )
                .join('')}
            </div>
          </section>
        </div>

        ${errorMsg ? `<div class="wiz-banner is-err" role="alert">${esc(errorMsg)}</div>` : ''}

        <footer class="v31-prefs-footer">
          <button type="button" class="vc-btn vc-btn-primary vc-btn-lg" id="v31PrefsApplyBtn" ${saving ? 'disabled' : ''}>
            ${saving ? esc(isAr ? 'جارٍ التطبيق…' : 'Applying…') : esc(tText('ovh.prefs.prefsApplyContinue'))}
          </button>
        </footer>
      </div>
    `

    overlay.querySelector('#v31PrefsLangBtn')?.addEventListener('click', async () => {
      if (saving || disposed || langSwitching) return
      langSwitching = true
      const next = getLang() === 'ar' ? 'en' : 'ar'
      try {
        await invoke('set_language', { language: next })
        setLang(next)
        ctx.refreshLang()
        if (!disposed) render()
      } catch (err) {
        errorMsg = err instanceof Error ? err.message : String(err)
        if (!disposed) render()
      } finally {
        langSwitching = false
      }
    })
    overlay.querySelectorAll<HTMLButtonElement>('[data-v31-preset]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const id = normalizeTierId(btn.dataset.v31Preset)
        if (!id || id === selectedPreset || saving) return
        selectedPreset = id
        userChangedPreset = true
        render()
      })
    })
    overlay.querySelector('#v31PrefsUseRec')?.addEventListener('click', () => {
      if (selectedPreset === recommendedPreset || saving) return
      selectedPreset = recommendedPreset
      userChangedPreset = true
      render()
    })
    overlay.querySelectorAll<HTMLButtonElement>('[data-v31-lang]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = btn.dataset.v31Lang as ArabicMode | undefined
        if (!mode || mode === gameLangMode || saving) return
        gameLangMode = mode
        render()
      })
    })
    overlay.querySelector<HTMLSelectElement>('#v31PrefsFont')?.addEventListener('change', (ev) => {
      const val = (ev.currentTarget as HTMLSelectElement).value as ArabicFont
      if (val) arabicFont = val
    })
    overlay.querySelectorAll<HTMLButtonElement>('[data-v31-input]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const mode = btn.dataset.v31Input as InputMode | undefined
        if (!mode || mode === inputMode || saving) return
        inputMode = mode
        render()
      })
    })
    overlay.querySelector('#v31PrefsApplyBtn')?.addEventListener('click', () => void applyAndContinue())
  }

  const applyAndContinue = async () => {
    if (saving || disposed) return
    saving = true
    errorMsg = ''
    render()
    try {
      // Apply preset whenever user changed it or it differs from initial active preset (never touches bindings.ini or saves).
      if (userChangedPreset || (initialActivePreset && selectedPreset !== initialActivePreset)) {
        await invoke('lmb_apply_preset', { presetId: selectedPreset })
      }
      const prevMode = ctx.config.arabicMode ?? 'off'
      const prevFont = ctx.config.arabicFont ?? 'ibm_plex'
      let nextMode = prevMode
      let nextFont = prevFont
      if (gameLangMode !== prevMode || (gameLangMode !== 'off' && arabicFont !== prevFont)) {
        const arStatus = await invoke<ArabicModStatus>('set_arabic_mod', {
          larpExe: ctx.config.paths.larpExe,
          mode: gameLangMode,
          font: arabicFont,
          downloadIfMissing: true,
        })
        nextMode = arStatus?.activeMode ?? gameLangMode
        nextFont = arStatus?.activeFont ?? arabicFont
      }
      const nextConfig = {
        ...ctx.config,
        arabicMode: nextMode,
        arabicFont: nextFont,
        hardwareTier: selectedPreset,
        autoTuneMode: selectedPreset as typeof ctx.config.autoTuneMode,
        launch: { ...ctx.config.launch, inputMode },
      }
      ctx.setConfig(nextConfig)
      await ctx.saveConfig()
      const updatedCfg = await invoke<typeof nextConfig>('mark_prefs_wizard_seen')
      if (updatedCfg && typeof updatedCfg === 'object' && 'paths' in updatedCfg) {
        ctx.setConfig(updatedCfg)
      }
      if (!disposed) onDone()
    } catch (err) {
      errorMsg = err instanceof Error ? err.message : String(err)
      saving = false
      if (!disposed) render()
    }
  }

  render()

  void (async () => {
    try {
      const lmb = await invoke<LmbStateDto>('lmb_get_state')
      if (disposed || !lmb) return
      if (Array.isArray(lmb.presets)) presets = lmb.presets as LmbPresetWithVram[]
      const rec = normalizeTierId(lmb.recommendedPreset)
      if (rec) {
        recommendedPreset = rec
        if (!initialActivePreset) selectedPreset = rec
      }
      initialActivePreset = (lmb.activePreset ?? '').trim().toLowerCase()
      render()
    } catch {
      // Non-fatal: fallback VRAM thresholds remain active.
    }
  })()

  return () => {
    disposed = true
    overlay.remove()
  }
}
