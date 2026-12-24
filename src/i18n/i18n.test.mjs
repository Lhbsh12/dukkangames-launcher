import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { build } from 'esbuild'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = resolve(HERE, '..', '..')

let mod
let tmpOutDir

test.before(async () => {
  tmpOutDir = mkdtempSync(join(tmpdir(), 'dukkan-i18n-test-'))
  const outfile = join(tmpOutDir, 'i18n.mjs')
  await build({
    entryPoints: [resolve(REPO_ROOT, 'src', 'i18n', 'index.ts')],
    bundle: true,
    format: 'esm',
    platform: 'neutral',
    mainFields: ['module', 'main'],
    outfile,
    logLevel: 'silent',
  })
  mod = await import(pathToFileURL(outfile).href)
})

test.after(() => {
  if (tmpOutDir) {
    rmSync(tmpOutDir, { recursive: true, force: true })
  }
})

test('escapeHtml escapes &, <, >, ", and single quotes once', () => {
  assert.equal(
    mod.escapeHtml(`<script>alert("x" & 'y')</script>`),
    '&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;',
  )
})

test('t() escapes both templates and interpolated vars with zero double-escaping', () => {
  mod.setLang('en')
  assert.equal(mod.t('ovh.advanced.sections.graphics'), 'Quality &amp; Textures')
  assert.equal(mod.t('ovh.advanced.sections.displayHdr'), 'Display &amp; HDR')

  const xss = `<script>alert('xss')</script> & "quote"`
  const out = mod.t('ovh.prefs.prefsVramWarningBody', {
    presetVram: xss,
    gpuVram: '8 GB',
  })
  assert.ok(!out.includes('<script>'), 'raw <script> must not appear')
  assert.ok(!out.includes('<bdi'), 't() must escape template markup for raw innerHTML safety')
  assert.ok(out.includes('&lt;bdi dir=&quot;ltr&quot; class=&quot;ltr-isolate&quot;&gt;'))
  assert.ok(out.includes('&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt; &amp; &quot;quote&quot;'))
  assert.ok(!out.includes('&amp;amp;'), 'must never double-escape')
})

test('tText() returns raw plain text for textContent/esc() callers in EN and AR', () => {
  mod.setLang('en')
  assert.equal(mod.tText('ovh.advanced.sections.graphics'), 'Quality & Textures')
  assert.equal(
    mod.escapeHtml(mod.tText('ovh.advanced.sections.graphics')),
    'Quality &amp; Textures',
  )
  const fallbackEn = mod.tText('ovh.wizard.stepFallbackWarn')
  assert.ok(fallbackEn.includes('Step 1'))

  mod.setLang('ar')
  const fallbackAr = mod.tText('ovh.wizard.stepFallbackWarn')
  assert.ok(fallbackAr.includes('الخطوة 1'))
  assert.notEqual(fallbackAr, 'ovh.wizard.stepFallbackWarn')
})

test('tHtml() preserves trusted <bdi dir="ltr" class="ltr-isolate"> and <b> markup while escaping vars in EN & AR', () => {
  const xssPayload = `<img src=x onerror="alert('xss')">&`
  const escapedPayload = `&lt;img src=x onerror=&quot;alert(&#39;xss&#39;)&quot;&gt;&amp;`

  for (const lang of ['en', 'ar']) {
    mod.setLang(lang)

    const subtitle = mod.tHtml('ovh.prefs.prefsSheetSubtitle')
    assert.ok(subtitle.includes('<bdi dir="ltr" class="ltr-isolate">v3.1.0</bdi>'), `${lang} subtitle missing ltr-isolate`)

    const vramWarn = mod.tHtml('ovh.prefs.prefsVramWarningBody', {
      presetVram: xssPayload,
      gpuVram: '8.0 GB',
    })
    assert.ok(
      vramWarn.includes(`<bdi dir="ltr" class="ltr-isolate">${escapedPayload}</bdi>`),
      `${lang} vramWarn must preserve <bdi> and escape var`,
    )
    assert.ok(!vramWarn.includes('<img'), `${lang} vramWarn leaked unescaped img tag`)
    assert.ok(!vramWarn.includes('&amp;amp;'), `${lang} vramWarn double-escaped`)

    const savesKept = mod.tHtml('ovh.prefs.prefsSavesKept', { count: '12' })
    assert.ok(savesKept.includes('<bdi dir="ltr" class="ltr-isolate">12</bdi>'))

    const compatKeys = [
      'ovh.compat.compatSummary',
      'ovh.compat.compatDesc',
      'ovh.compat.compatSettingsWarn',
      'ovh.compat.compatDownloadBtn',
      'ovh.compat.compatDownloading',
      'ovh.compat.compatLaunchBtn',
      'ovh.compat.compatInstalled',
      'ovh.compat.compatNotPublished',
      'ovh.compat.compatVerifyError',
    ]
    for (const key of compatKeys) {
      const rendered = mod.tHtml(key)
      assert.ok(
        rendered.includes('<bdi dir="ltr" class="ltr-isolate">'),
        `${lang} ${key} missing <bdi dir="ltr" class="ltr-isolate">`,
      )
      assert.ok(
        !/<bdi\s+dir="ltr">/.test(rendered),
        `${lang} ${key} has bare <bdi dir="ltr"> without class="ltr-isolate"`,
      )
    }

    const titleSetup = mod.tHtml('titles.setup')
    assert.ok(titleSetup.includes('<b>') && titleSetup.includes('</b>'), `${lang} titles.setup missing <b>`)
  }

  assert.equal(mod.tHtml('missing.<script>key</script>'), 'missing.&lt;script&gt;key&lt;/script&gt;')
})

test('ovh.compat.classic* and ovh.system.whatsNewBtn have EN/AR parity, zero jargon, and ltr-isolate version wrapping', () => {
  const classicKeys = [
    'ovh.compat.classicTitle',
    'ovh.compat.classicSubtitle',
    'ovh.compat.classicBtn',
    'ovh.compat.classicBtnDetected',
    'ovh.compat.classicBusy',
    'ovh.compat.classicDialogTitle',
    'ovh.compat.classicAcceptSaves',
    'ovh.compat.classicAcceptKeepV3',
    'ovh.compat.classicAcceptSpace',
    'ovh.compat.classicShortcutLabel',
    'ovh.compat.classicCancel',
    'ovh.compat.classicAcceptConfirm',
    'ovh.compat.classicRetry',
    'ovh.compat.classicFallbackLink',
    'ovh.compat.classicFallbackGuide',
  ]
  const jargonTerms = [
    'Ed25519',
    'settings.ini',
    'lmb.toml',
    'cache-v06',
    'runtime',
    'DukkanGamesPort.exe',
  ]
  const bdiVersionKeys = [
    'ovh.compat.classicTitle',
    'ovh.compat.classicSubtitle',
    'ovh.compat.classicBtn',
    'ovh.compat.classicBusy',
    'ovh.compat.classicDialogTitle',
    'ovh.compat.classicAcceptKeepV3',
    'ovh.compat.classicAcceptSpace',
    'ovh.compat.classicAcceptConfirm',
    'ovh.system.whatsNewBtn',
  ]

  for (const lang of ['en', 'ar']) {
    mod.setLang(lang)

    for (const key of [...classicKeys, 'ovh.system.whatsNewBtn']) {
      const rendered = mod.tHtml(key, { ver: 'v0.8.0' })
      assert.notEqual(rendered, key, `${lang} missing translation for ${key}`)
      assert.ok(rendered.trim().length > 0, `${lang} empty translation for ${key}`)
      assert.ok(
        !/<bdi\s+dir="ltr">/.test(rendered),
        `${lang} ${key} has bare <bdi dir="ltr"> without class="ltr-isolate"`,
      )
    }

    for (const key of classicKeys) {
      const text = mod.tText(key, { ver: 'v0.8.0' })
      for (const jargon of jargonTerms) {
        assert.ok(
          !text.toLowerCase().includes(jargon.toLowerCase()),
          `${lang} ${key} must not contain jargon "${jargon}"`,
        )
      }
    }

    for (const key of bdiVersionKeys) {
      const rendered = mod.tHtml(key)
      assert.ok(
        rendered.includes('<bdi dir="ltr" class="ltr-isolate">'),
        `${lang} ${key} missing <bdi dir="ltr" class="ltr-isolate"> wrapping`,
      )
    }

    const detected = mod.tHtml('ovh.compat.classicBtnDetected', { ver: 'v0.8.0' })
    assert.ok(
      detected.includes('<bdi dir="ltr" class="ltr-isolate">v0.8.0</bdi>'),
      `${lang} classicBtnDetected must wrap {ver} in ltr-isolate`,
    )

    const space = mod.tHtml('ovh.compat.classicAcceptSpace')
    assert.ok(
      space.includes('<bdi dir="ltr" class="ltr-isolate">~650 MB</bdi>'),
      `${lang} classicAcceptSpace must wrap ~650 MB in ltr-isolate`,
    )
    assert.ok(
      space.includes('<bdi dir="ltr" class="ltr-isolate">~3.5–4 GB</bdi>'),
      `${lang} classicAcceptSpace must wrap ~3.5–4 GB in ltr-isolate`,
    )

    const whatsNew = mod.tHtml('ovh.system.whatsNewBtn')
    assert.ok(
      whatsNew.includes('<bdi dir="ltr" class="ltr-isolate">v3.1.0</bdi>'),
      `${lang} whatsNewBtn must wrap v3.1.0 in ltr-isolate`,
    )
  }
})
