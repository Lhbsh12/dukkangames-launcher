import { invoke } from '@tauri-apps/api/core'
import { getLang } from '../i18n/index'
import type { Config } from '../types'

interface ShaderPrepStatus {
  ready?: boolean
  reason?: string
  cacheDir?: string
}

interface EngineMeta {
  version?: string
  buildId?: string
  build_id?: string
  sha256?: string
}

const bdi = (v: string) => `<bdi dir="ltr" class="ltr-isolate">${esc(v)}</bdi>`
const esc = (v: string) =>
  v.replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] ?? c))

export function mountDiagnosticsView(container: HTMLElement, ctx?: { config?: Config }): void {
  const isAr = getLang() === 'ar'
  const dirLabel = document.documentElement.dir.toUpperCase()
  const config = ctx?.config
  let shaderStatus: ShaderPrepStatus | null = null
  let engineMeta: EngineMeta | null = null
  let reportText = ''
  let statusMsg = ''
  let errorMsg = ''

  const render = () => {
    container.innerHTML = `
      <section class="card" dir="${isAr ? 'rtl' : 'ltr'}">
        <div class="card-head">
          <h2 class="card-title">${isAr ? 'التشخيص وتحديث المحرك' : 'Diagnostics & Engine Health'}</h2>
          <span class="status-pill is-ok">${bdi('v3.0.1')}</span>
        </div>
        <p class="card-desc">${
          isAr
            ? 'ملخص تشخيصي نظيف وآمن للدعم الفني دون كشف المسارات الخاصة أو الرموز.'
            : 'Scrubbed diagnostics summary safe for support (no secrets or personal paths).'
        }</p>
        <div class="diag-kv-list">
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'المحرك المعتمد' : 'Sole Runner'}</span>
            <span class="diag-v">${bdi('DukkanGamesEngine.exe')}</span>
          </div>
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'حالة المظللات (cache-v08)' : 'Shaders (cache-v08)'}</span>
            <span class="diag-v">${shaderStatus ? (shaderStatus.ready ? (isAr ? 'جاهزة' : 'Ready') : esc(shaderStatus.reason ?? (isAr ? 'غير جاهزة' : 'Needs Prep'))) : isAr ? 'جارٍ الفحص…' : 'Checking…'}</span>
          </div>
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'اللغة والاتجاه' : 'Language & Direction'}</span>
            <span class="diag-v">${bdi(`${getLang().toUpperCase()} / ${dirLabel}`)}</span>
          </div>
          <div class="diag-kv">
            <span class="diag-k">${isAr ? 'إصدار المحرك البعيد' : 'Latest Verified Engine'}</span>
            <span class="diag-v">${engineMeta?.version ? bdi(`v${engineMeta.version}${engineMeta.build_id || engineMeta.buildId ? ` (${engineMeta.build_id ?? engineMeta.buildId})` : ''}`) : isAr ? 'غير مفحوص' : 'Not checked'}</span>
          </div>
        </div>
        <div style="display:flex;flex-wrap:wrap;gap:8px;margin-top:12px;">
          <button type="button" class="btn btn-primary btn-sm" id="diagBuildBtn">${isAr ? 'توليد تقرير التشخيص' : 'Build Diagnostics'}</button>
          <button type="button" class="btn btn-sm" id="diagCheckEngineBtn">${isAr ? 'فحص تحديث المحرك' : 'Check Engine Update'}</button>
          ${reportText ? `<button type="button" class="btn btn-sm" id="diagCopyBtn">${isAr ? 'نسخ التقرير' : 'Copy Report'}</button>` : ''}
        </div>
        ${errorMsg ? `<p class="card-desc" style="color:var(--danger);">${bdi(errorMsg)}</p>` : ''}
        ${statusMsg ? `<p class="card-desc" style="color:var(--ok);">${esc(statusMsg)}</p>` : ''}
        ${reportText ? `<pre class="diag-pre" dir="ltr" style="margin-top:10px;max-height:220px;overflow:auto;font-size:11.5px;padding:10px;border-radius:8px;background:rgba(0,0,0,0.35);white-space:pre-wrap;">${esc(reportText)}</pre>` : ''}
      </section>
    `

    container.querySelector('#diagBuildBtn')?.addEventListener('click', async () => {
      if (!config) return
      statusMsg = ''
      errorMsg = ''
      try {
        reportText = await invoke<string>('build_diagnostics', { config })
        statusMsg = isAr ? 'تم توليد التقرير النظيف.' : 'Scrubbed diagnostics report ready.'
      } catch (err) {
        errorMsg = String(err)
      }
      render()
    })

    container.querySelector('#diagCheckEngineBtn')?.addEventListener('click', async () => {
      statusMsg = ''
      errorMsg = ''
      try {
        engineMeta = await invoke<EngineMeta>('engine_check_update')
        statusMsg = isAr ? 'تم التحقق من توقيع بيان المحرك.' : 'Engine manifest signature verified.'
      } catch (err) {
        errorMsg = String(err)
      }
      render()
    })

    container.querySelector('#diagCopyBtn')?.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(reportText)
        statusMsg = isAr ? 'تم النسخ.' : 'Copied to clipboard.'
      } catch (err) {
        errorMsg = String(err)
      }
      render()
    })
  }

  render()
  if (config) {
    void invoke<ShaderPrepStatus>('shader_prep_status', { config })
      .then((res) => {
        shaderStatus = res
        render()
      })
      .catch(() => {
        shaderStatus = { ready: false, reason: 'Unavailable' }
        render()
      })
  }
}
