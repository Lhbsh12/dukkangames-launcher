import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { getLang } from './i18n/index'
import type {
  ActivationStatus,
  ArabicModStatus,
  ArabicProgress,
  Config,
  EngineEnsureResult,
  Package,
  ProcessStatus,
  RuntimeProgress,
  ShaderPrepStatus,
  ShellViewContext,
} from './types'

export type LaunchPhase =
  | 'idle'
  | 'checking'
  | 'runtimes'
  | 'arabic'
  | 'shaders'
  | 'launching'
  | 'error'

export interface LaunchPipelineState {
  phase: LaunchPhase
  stageIndex: 0 | 1 | 2 | 3
  title: string
  detail: string
  percent: number | null
  done: number | null
  total: number | null
  elapsedSec: number
  error: string | null
  canCancel: boolean
  needsWizard: boolean
}

export interface LaunchPipelineController {
  start(): Promise<void>
  cancel(): Promise<void>
  reset(): void
  notifyProcessExit(): void
  dismissError(): void
  dispose(): void
  getState(): LaunchPipelineState
  getSnapshot(): LaunchPipelineState
  setContext(nextCtx: ShellViewContext): void
  setCallbacks(onState: ((state: LaunchPipelineState) => void) | null): void
  subscribe(listener: (state: LaunchPipelineState) => void): () => void
}

export const IDLE_PIPELINE_STATE: LaunchPipelineState = {
  phase: 'idle',
  stageIndex: 0,
  title: '',
  detail: '',
  percent: null,
  done: null,
  total: null,
  elapsedSec: 0,
  error: null,
  canCancel: false,
  needsWizard: false,
}

export function formatElapsed(sec: number): string {
  const s = Math.max(0, Math.floor(sec))
  const m = Math.floor(s / 60)
  const r = s % 60
  return `${m}:${String(r).padStart(2, '0')}`
}

function fmtGbShort(bytes: number | null | undefined): string {
  if (!bytes || !Number.isFinite(bytes) || bytes <= 0) return '—'
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`
}

function formatPipelineError(raw: string, isAr: boolean): string {
  if (raw.includes('LAUNCHER_BUSY') || raw.includes('An operation is already running')) {
    return isAr
      ? 'توجد عملية تجهيز مظللات أو تشغيل جارية حالياً. انتظر لحظة حتى تنتهي ثم أعد المحاولة.'
      : 'Another operation (such as shader preparation) is already running. Please wait for it to finish and try again.'
  }
  return raw
}

function phaseTitle(phase: LaunchPhase, isAr: boolean): string | null {
  switch (phase) {
    case 'checking':
      return isAr ? 'جارٍ فحص ملفات اللعبة والتفعيل…' : 'Checking game files & activation…'
    case 'runtimes':
      return isAr ? 'جارٍ تجهيز حزم الرسوميات والتشغيل الأساسية…' : 'Installing essential runtimes & drivers…'
    case 'arabic':
      return isAr ? 'جارٍ تجهيز ملفات التعريب العربي…' : 'Preparing Arabic language pack…'
    case 'shaders':
      return isAr ? 'جارٍ تجهيز المظللات لأول تشغيل…' : 'Preparing shaders for first launch…'
    case 'launching':
      return isAr ? 'جارٍ تشغيل Grand Theft Auto VI…' : 'Launching Grand Theft Auto VI…'
    default:
      return null
  }
}

function phaseDefaultDetail(phase: LaunchPhase, isAr: boolean): string | null {
  switch (phase) {
    case 'checking':
      return isAr ? 'فحص تلقائي سريع قبل التشغيل.' : 'Quick automatic check before launch.'
    case 'arabic':
      return isAr ? 'تحميل ملفات التعريب الموثوقة تلقائياً…' : 'Downloading verified Arabic localization files…'
    case 'shaders':
      return isAr
        ? 'مرة واحدة فقط (~2–6 دقائق) للعب بدون أي تقطيع — ستعمل اللعبة تلقائياً فور الانتهاء.'
        : 'One-time setup (~2–6 min) for stutter-free play — GTA VI launches automatically when done.'
    case 'launching':
      return isAr ? 'كل شيء جاهز — استمتع باللعب!' : 'Everything is ready — enjoy Vice City!'
    default:
      return null
  }
}

export function createLaunchPipeline(
  initialCtx: ShellViewContext,
  initialOnState?: (state: LaunchPipelineState) => void,
): LaunchPipelineController {
  let ctx = initialCtx
  let callbackListener: ((state: LaunchPipelineState) => void) | null = initialOnState ?? null
  const subscribers = new Set<(state: LaunchPipelineState) => void>()
  let disposed = false
  let cancelledByUser = false
  let cancelling = false
  let active = false
  let runToken = 0
  let elapsedTimer: number | null = null
  let unlistenRuntime: UnlistenFn | null = null
  let unlistenArabic: UnlistenFn | null = null
  let unlistenProcess: UnlistenFn | null = null
  let cancelShaderWait: (() => void) | null = null
  let current: LaunchPipelineState = { ...IDLE_PIPELINE_STATE }
  let currentLang: 'en' | 'ar' = getLang()
  let customDetail = false

  const formatLocalizedProgressDetail = (
    phase: LaunchPhase,
    isAr: boolean,
    done: number | null,
    total: number | null,
  ): string | null => {
    if (phase === 'shaders' && done !== null && total !== null && total > 0) {
      return isAr
        ? `تجهيز المظللات (${done} / ${total}) — مرة واحدة فقط للعب بدون تقطيع.`
        : `Preparing shaders (${done} / ${total}) — one-time setup for stutter-free play.`
    }
    return phaseDefaultDetail(phase, isAr)
  }

  const relocalizeSnapshot = () => {
    const lang = getLang()
    if (lang === currentLang) return
    currentLang = lang
    const isAr = lang === 'ar'
    const nextTitle = phaseTitle(current.phase, isAr)
    const nextDetail = !customDetail
      ? formatLocalizedProgressDetail(current.phase, isAr, current.done, current.total)
      : null
    if (nextTitle !== null || nextDetail !== null) {
      current = {
        ...current,
        title: nextTitle ?? current.title,
        detail: nextDetail ?? current.detail,
      }
    }
  }

  const notifyAll = () => {
    callbackListener?.(current)
    for (const listener of subscribers) {
      listener(current)
    }
  }

  const emit = (patch: Partial<LaunchPipelineState>) => {
    if (disposed) return
    currentLang = getLang()
    current = { ...current, ...patch }
    notifyAll()
  }

  const stopElapsed = () => {
    if (elapsedTimer !== null) {
      window.clearInterval(elapsedTimer)
      elapsedTimer = null
    }
  }

  const startElapsed = () => {
    stopElapsed()
    const startedAt = Date.now()
    elapsedTimer = window.setInterval(() => {
      if (disposed) {
        stopElapsed()
        return
      }
      emit({ elapsedSec: Math.floor((Date.now() - startedAt) / 1000) })
    }, 1000)
  }

  const clearListeners = () => {
    if (unlistenRuntime) {
      unlistenRuntime()
      unlistenRuntime = null
    }
    if (unlistenArabic) {
      unlistenArabic()
      unlistenArabic = null
    }
    if (unlistenProcess) {
      unlistenProcess()
      unlistenProcess = null
    }
  }

  const waitForShadersFinish = async (cfg: Config): Promise<{ ok: boolean; error?: string; canceled?: boolean }> => {
    return new Promise((resolve) => {
      let settled = false
      const finish = (res: { ok: boolean; error?: string; canceled?: boolean }) => {
        if (settled) return
        settled = true
        cancelShaderWait = null
        if (unlistenProcess) {
          unlistenProcess()
          unlistenProcess = null
        }
        resolve(res)
      }
      cancelShaderWait = () => finish({ ok: false, canceled: true })

      void listen<ProcessStatus>('process-status', (ev) => {
        const st = ev.payload
        if (!st || st.kind !== 'shaders') return
        const done = typeof st.done === 'number' ? st.done : null
        const total = typeof st.total === 'number' && st.total > 0 ? st.total : null
        const pct = done !== null && total !== null ? Math.min(100, Math.round((done / total) * 100)) : null
        if (st.active) {
          const isAr = getLang() === 'ar'
          const rawMsg = (st.message ?? '').trim()
          const isGenericProgressMsg =
            !rawMsg ||
            (done !== null &&
              total !== null &&
              new RegExp(`\\b${done}\\s*\\/\\s*${total}\\b`).test(rawMsg))
          customDetail = !isGenericProgressMsg
          const detail = isGenericProgressMsg
            ? (formatLocalizedProgressDetail('shaders', isAr, done, total) ?? '')
            : rawMsg
          emit({
            phase: 'shaders',
            stageIndex: 2,
            title: phaseTitle('shaders', isAr) ?? '',
            detail,
            done,
            total,
            percent: pct,
            canCancel: true,
          })
          return
        }
        if (cancelledByUser || st.code === 'canceled') {
          finish({ ok: false, canceled: true })
        } else if (!st.failed && st.shaderVerified === true) {
          finish({ ok: true })
        } else {
          finish({ ok: false, error: st.message || 'Shader preparation failed.' })
        }
      })
        .then((fn) => {
          if (settled || disposed) {
            fn()
            return
          }
          unlistenProcess = fn
          return invoke('start_process', { config: cfg, kind: 'shaders', changes: {} })
        })
        .catch((err) => {
          finish({ ok: false, error: String(err) })
        })
    })
  }

  const start = async () => {
    if (active || disposed) return
    active = true
    cancelledByUser = false
    const myRun = ++runToken
    const isStale = () => cancelledByUser || disposed || myRun !== runToken
    const isAr = () => getLang() === 'ar'

    try {
      customDetail = false
      emit({
        ...IDLE_PIPELINE_STATE,
        phase: 'checking',
        stageIndex: 1,
        title: phaseTitle('checking', isAr()) ?? '',
        detail: phaseDefaultDetail('checking', isAr()) ?? '',
        canCancel: false,
      })

      // 1. Auto-detect game folder if missing.
      let cfg = ctx.config
      if (!cfg.paths.gameDir) {
        const found = await invoke<string | null>('auto_find_game_dir').catch(() => null)
        if (found) {
          cfg = { ...cfg, paths: { ...cfg.paths, gameDir: found } }
          ctx.setConfig(cfg)
          await ctx.saveConfig().catch(() => undefined)
          cfg = ctx.config
        }
      }

      if (!cfg.paths.gameDir) {
        emit({
          phase: 'error',
          stageIndex: 0,
          title: isAr() ? 'لم يتم العثور على ملفات اللعبة' : 'Game Files Not Found',
          detail: isAr() ? 'افتح معالج الإعداد لاختيار مجلد اللعبة أو تحميلها.' : 'Open the Setup Wizard to locate or download GTA VI.',
          error: isAr() ? 'ملفات اللعبة غير محددة بعد.' : 'Game folder is not configured yet.',
          needsWizard: true,
          canCancel: false,
        })
        return
      }

      // 2. Check activation receipt.
      const act = await invoke<ActivationStatus>('activation_status')
      if (isStale()) return
      if (!act?.valid) {
        const msg =
          act.reason === 'pc_mismatch'
            ? isAr()
              ? 'رمز التفعيل مرتبط بجهاز آخر. تواصل مع واتساب لإعادة الربط.'
              : 'Activation code is linked to another PC. Contact WhatsApp support.'
            : isAr()
              ? 'يرجى إدخال رمز التفعيل أولاً في معالج الإعداد.'
              : 'Please enter your activation code first in Setup.'
        emit({
          phase: 'error',
          stageIndex: 0,
          title: isAr() ? 'التفعيل مطلوب' : 'Activation Required',
          detail: msg,
          error: msg,
          needsWizard: true,
          canCancel: false,
        })
        return
      }

      // 2b. Ensure engine binary is installed locally (never runs before runtime/Arabic).
      const engEnsure = await invoke<EngineEnsureResult>('engine_ensure_installed', {
        config: cfg,
      }).catch((err) => {
        throw new Error(
          isAr() ? `تعذر التحقق من ملف المحرك: ${String(err)}` : `Could not verify DukkanGamesEngine.exe: ${String(err)}`,
        )
      })
      if (isStale()) return
      if (engEnsure && engEnsure.ready && engEnsure.exePath) {
        const nextCacheDir = engEnsure.cacheDir || ctx.config.paths.cacheDir
        if (
          engEnsure.exePath !== ctx.config.paths.larpExe ||
          nextCacheDir !== ctx.config.paths.cacheDir
        ) {
          cfg = {
            ...ctx.config,
            paths: {
              ...ctx.config.paths,
              larpExe: engEnsure.exePath,
              cacheDir: nextCacheDir,
            },
          }
          ctx.setConfig(cfg)
          await ctx.saveConfig().catch(() => undefined)
          cfg = ctx.config
        }
      } else if (engEnsure && !engEnsure.ready) {
        emit({
          phase: 'error',
          stageIndex: 0,
          title: isAr() ? 'المحرك غير جاهز بعد' : 'Engine Not Ready Yet',
          detail: isAr()
            ? 'تعذر تجهيز ملف المحرك DukkanGamesEngine.exe تلقائياً. افتح معالج الإعداد لإكمال التثبيت.'
            : 'Could not prepare DukkanGamesEngine.exe automatically. Open Setup Wizard to finish install.',
          error: isAr() ? 'المحرك غير مثبت.' : 'Engine executable is missing.',
          needsWizard: true,
          canCancel: false,
        })
        return
      }

      // 3. Auto-download ALL missing required runtimes (do NOT silently swallow errors).
      const runtimes = await invoke<Package[]>('runtime_status', { larpExe: cfg.paths.larpExe }).catch((err) => {
        throw new Error(
          isAr() ? `تعذر فحص حزم التشغيل: ${String(err)}` : `Could not check required runtimes: ${String(err)}`,
        )
      })
      if (isStale()) return
      const missingRequired = runtimes.filter((pkg) => !pkg.optional && pkg.status !== 'Verified')
      if (missingRequired.length > 0) {
        startElapsed()
        customDetail = true
        emit({
          phase: 'runtimes',
          stageIndex: 1,
          title: phaseTitle('runtimes', isAr()) ?? '',
          detail: isAr()
            ? `جارٍ تحميل والتحقق من ${missingRequired.length} حزم مطلوبة (DLSS / XeSS / Streamline / D3D12)…`
            : `Downloading & verifying ${missingRequired.length} required runtime pack(s)…`,
          percent: null,
          canCancel: false,
        })
        unlistenRuntime = await listen<RuntimeProgress>('runtime-progress', (ev) => {
          const p = ev.payload
          if (!p || disposed) return
          const pct = p.total && p.total > 0 ? Math.min(100, Math.round((p.bytes / p.total) * 100)) : null
          customDetail = Boolean(p.message || p.id)
          emit({
            phase: 'runtimes',
            stageIndex: 1,
            detail: p.message || p.id,
            percent: pct,
            done: p.bytes,
            total: p.total ?? null,
          })
        }).catch(() => null)

        const installed = await invoke<Package[]>('install_runtimes', { larpExe: cfg.paths.larpExe, id: null })
        if (unlistenRuntime) {
          unlistenRuntime()
          unlistenRuntime = null
        }
        stopElapsed()
        if (isStale()) return
        const stillMissing = Array.isArray(installed)
          ? installed.filter((pkg) => !pkg.optional && pkg.status !== 'Verified')
          : []
        if (stillMissing.length > 0) {
          throw new Error(
            isAr()
              ? `تعذّر التحقق من ${stillMissing.length} حزم مطلوبة.`
              : `Could not verify ${stillMissing.length} required runtime pack(s).`,
          )
        }
      }

      if (isStale()) return

      // 4. Ensure Arabic localization pack is downloaded & staged when Arabic is active.
      if (cfg.arabicMode === 'full' || cfg.arabicMode === 'subtitles') {
        const arStatus = await invoke<ArabicModStatus>('arabic_mod_status', {
          larpExe: cfg.paths.larpExe,
          fallbackFont: cfg.arabicFont,
        })
        if (isStale()) return
        if (
          !arStatus.installed ||
          arStatus.missingCount > 0 ||
          arStatus.activeMode !== cfg.arabicMode ||
          arStatus.activeFont !== cfg.arabicFont
        ) {
          startElapsed()
          customDetail = false
          emit({
            phase: 'arabic',
            stageIndex: 1,
            title: phaseTitle('arabic', isAr()) ?? '',
            detail: phaseDefaultDetail('arabic', isAr()) ?? '',
            percent: null,
            canCancel: false,
          })
          unlistenArabic = await listen<ArabicProgress>('arabic-progress', (ev) => {
            const p = ev.payload
            if (!p || disposed) return
            const pct = p.total && p.total > 0 ? Math.min(100, Math.round((p.bytes / p.total) * 100)) : null
            customDetail = Boolean(p.message || p.stage)
            emit({
              phase: 'arabic',
              stageIndex: 1,
              detail: p.message || p.stage,
              percent: pct,
            })
          }).catch(() => null)
          await invoke('set_arabic_mod', {
            larpExe: cfg.paths.larpExe,
            mode: cfg.arabicMode,
            font: cfg.arabicFont,
            downloadIfMissing: true,
          })
          if (unlistenArabic) {
            unlistenArabic()
            unlistenArabic = null
          }
          stopElapsed()
        }
      }

      if (isStale()) return

      // 5. First-time shader preparation check & seamless auto-compile -> auto-launch.
      const shaderStatus = await invoke<ShaderPrepStatus>('shader_prep_status', { config: cfg })
      if (isStale()) return
      if (!shaderStatus.verified) {
        if (shaderStatus.reason === 'missing_paths') {
          const msg = isAr()
            ? 'ملف محرك التشغيل (DukkanGamesEngine.exe) غير موجود بعد. افتح معالج الإعداد لإكمال التثبيت.'
            : 'DukkanGamesEngine.exe is not installed yet. Open Setup Wizard to finish setup.'
          emit({
            phase: 'error',
            stageIndex: 0,
            title: isAr() ? 'المحرك غير جاهز بعد' : 'Engine Not Ready Yet',
            detail: msg,
            error: msg,
            needsWizard: true,
            canCancel: false,
          })
          return
        }
        if (shaderStatus.spaceOk === false) {
          const drive = shaderStatus.spaceDrive ?? ''
          const need = fmtGbShort(shaderStatus.spaceShortageBytes ?? shaderStatus.spaceRequiredBytes)
          const msg = isAr()
            ? `المساحة غير كافية على القرص ${drive} لتجهيز المظللات. المطلوب تحرير ${need} تقريباً.`
            : `Not enough free space on ${drive} to prepare shaders. Please free about ${need}.`
          emit({
            phase: 'error',
            stageIndex: 2,
            title: isAr() ? 'مساحة القرص منخفضة' : 'Low Disk Space',
            detail: msg,
            error: msg,
            canCancel: false,
          })
          return
        }

        startElapsed()
        customDetail = false
        emit({
          phase: 'shaders',
          stageIndex: 2,
          title: phaseTitle('shaders', isAr()) ?? '',
          detail: phaseDefaultDetail('shaders', isAr()) ?? '',
          done: 0,
          total: null,
          percent: null,
          elapsedSec: 0,
          canCancel: true,
        })

        const shaderRes = await waitForShadersFinish(cfg)
        if (isStale()) return
        stopElapsed()
        if (!shaderRes.ok) {
          if (shaderRes.canceled) {
            emit({ ...IDLE_PIPELINE_STATE })
            return
          }
          const msg = formatPipelineError(
            shaderRes.error || (isAr() ? 'تعذر تجهيز المظللات.' : 'Shader preparation failed.'),
            isAr(),
          )
          emit({
            phase: 'error',
            stageIndex: 2,
            title: isAr() ? 'توقف تجهيز المظللات' : 'Shader Preparation Stopped',
            detail: msg,
            error: msg,
            canCancel: false,
          })
          return
        }
      }

      if (isStale()) return

      // 6. Auto-launch Grand Theft Auto VI!
      customDetail = false
      emit({
        phase: 'launching',
        stageIndex: 3,
        title: phaseTitle('launching', isAr()) ?? '',
        detail: phaseDefaultDetail('launching', isAr()) ?? '',
        percent: 100,
        canCancel: false,
      })

      await ctx.launchGame()
      if (myRun === runToken) {
        emit({ ...IDLE_PIPELINE_STATE })
      }
    } catch (err) {
      if (myRun !== runToken) return
      stopElapsed()
      clearListeners()
      const msg = formatPipelineError(String(err), getLang() === 'ar')
      emit({
        phase: 'error',
        stageIndex: 0,
        title: getLang() === 'ar' ? 'تعذر التشغيل' : 'Launch Failed',
        detail: msg,
        error: msg,
        canCancel: false,
      })
    } finally {
      if (myRun === runToken) {
        active = false
        stopElapsed()
        clearListeners()
      }
    }
  }

  const reset = () => {
    runToken += 1
    cancelledByUser = true
    if (cancelShaderWait) {
      cancelShaderWait()
    }
    stopElapsed()
    clearListeners()
    active = false
    emit({ ...IDLE_PIPELINE_STATE })
  }

  const cancel = async () => {
    if (cancelling) return
    cancelling = true
    const myCancel = ++runToken
    cancelledByUser = true
    if (cancelShaderWait) {
      cancelShaderWait()
    }
    try {
      await invoke('stop_process').catch(() => undefined)
    } finally {
      cancelling = false
      if (myCancel === runToken) {
        reset()
      }
    }
  }

  const notifyProcessExit = () => {
    // Only reset if no in-flight pipeline run is active; `start()` owns its own
    // `process-status` listener and transition to idle/error so transient
    // `syncProcessState()` polls (e.g., EN↔AR remounts or window focus) cannot
    // abort active checking/runtimes/arabic/shaders/launching progress.
    if (active || current.phase === 'error' || current.phase === 'idle') return
    reset()
  }

  const dismissError = () => {
    if (active) return
    stopElapsed()
    clearListeners()
    emit({ ...IDLE_PIPELINE_STATE })
  }

  const dispose = () => {
    disposed = true
    runToken += 1
    if (cancelShaderWait) {
      cancelShaderWait()
    }
    stopElapsed()
    clearListeners()
    subscribers.clear()
    callbackListener = null
  }

  const getSnapshot = (): LaunchPipelineState => {
    relocalizeSnapshot()
    return current
  }

  const setContext = (nextCtx: ShellViewContext) => {
    ctx = nextCtx
  }

  const setCallbacks = (onState: ((state: LaunchPipelineState) => void) | null) => {
    callbackListener = onState
  }

  const subscribe = (listener: (state: LaunchPipelineState) => void): (() => void) => {
    subscribers.add(listener)
    relocalizeSnapshot()
    listener(current)
    return () => {
      subscribers.delete(listener)
    }
  }

  return {
    start,
    cancel,
    reset,
    notifyProcessExit,
    dismissError,
    dispose,
    getState: getSnapshot,
    getSnapshot,
    setContext,
    setCallbacks,
    subscribe,
  }
}

let sharedPipeline: LaunchPipelineController | null = null

export function getSharedLaunchPipeline(ctx: ShellViewContext): LaunchPipelineController {
  if (!sharedPipeline) {
    sharedPipeline = createLaunchPipeline(ctx)
  } else {
    sharedPipeline.setContext(ctx)
  }
  return sharedPipeline
}

export function disposeSharedLaunchPipeline(): void {
  if (sharedPipeline) {
    sharedPipeline.dispose()
    sharedPipeline = null
  }
}
