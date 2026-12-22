const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const { open } = window.__TAURI__.dialog;
const { getCurrentWindow } = window.__TAURI__.window;

const $ = (id) => document.getElementById(id);

const state = {
  lang: 'en',
  step: 1,
  audioMuted: false,
  wizard: null,
  manifest: null,
  drives: [],
  selectedGameDir: '',
  selectedPortDir: '',
  preflightOk: false,
  downloading: false,
  downloadPaused: false,
  downloadDone: false,
  portInstalled: false,
  portInstalling: false,
  setupUpdate: null,
  dict: {},
};

const dictionaries = {};

async function loadLocales() {
  const [enRes, arRes] = await Promise.all([
    fetch('locales/en.json').then((r) => r.json()),
    fetch('locales/ar.json').then((r) => r.json()),
  ]);
  dictionaries.en = enRes;
  dictionaries.ar = arRes;
}

function t(key, vars = {}) {
  let str = (state.dict && state.dict[key]) || key;
  for (const [k, v] of Object.entries(vars)) {
    str = str.replaceAll(`{${k}}`, String(v));
  }
  return str;
}

// Background audio intentionally removed in v3.0.0.
const audioCtrl = {
  startOpeningTrack() {},
  transitionToDownloadLoop() {},
  pauseDownloadLoop() {},
  stopAll() {},
  applyMute() {},
};

function updateAudioButtonUi() {}

function applyTranslations() {
  state.dict = dictionaries[state.lang] || dictionaries.en;
  document.documentElement.lang = state.lang;
  document.documentElement.dir = state.lang === 'ar' ? 'rtl' : 'ltr';

  $('btnLangToggle').textContent = state.lang === 'ar' ? 'English' : 'العربية';
  $('txtSupportHeader').textContent = t('supportHeader');
  $('txtShowcaseChip').textContent = t('showcaseChip');
  $('txtShowcaseTitle').textContent = t('showcaseTitle');
  $('lblStep1').textContent = t('step1');
  $('lblStep2').textContent = t('step2');
  $('lblStep3').textContent = t('step3');
  $('lblStep4').textContent = t('step4');
  $('lblStep5').textContent = t('step5');

  $('s1Kicker').textContent = t('s1Kicker');
  $('s1Title').textContent = t('s1Title');
  $('s1Lead').textContent = t('s1Lead');
  $('btnNext1').textContent = t('continueBtn');

  $('s2Kicker').textContent = t('s2Kicker');
  $('s2Title').textContent = t('s2Title');
  $('s2Lead').textContent = t('s2Lead');
  $('lblChooseDrive').textContent = t('lblChooseDrive');
  $('btnRecheckPc').textContent = t('recheckPcBtn');
  $('btnBrowseCustom').textContent = t('browseCustom');
  $('lblLayoutGame').textContent = t('lblLayoutGame');
  $('lblLayoutPort').textContent = t('lblLayoutPort');
  $('btnBack2').textContent = t('backBtn');
  $('btnNext2').textContent = t('btnNext2');

  $('s3Kicker').textContent = t('s3Kicker');
  $('s3Title').textContent = t('s3Title');
  $('s3Lead').textContent = t('s3Lead');
  $('lblCode').textContent = t('lblCode');
  $('btnPasteCode').textContent = t('pasteBtn');
  $('btnBuyCodeStep3').textContent = t('buyCodeCta');
  $('btnBuyCodeStep3').hidden = Boolean(state.wizard?.hasCachedActivation);
  $('btnCodeWhatsApp').textContent = t('codeSupportBtn');
  $('btnBack3').textContent = t('backBtn');
  $('btnActivate').textContent = t('activateBtn');

  $('s4Kicker').textContent = t('s4Kicker');
  $('s4Title').textContent = t('s4Title');
  $('s4Lead').textContent = t('s4Lead');
  if (!state.downloading && !state.downloadDone && !state.downloadPaused) {
    $('dlCurrentFile').textContent = t('dlReady');
  }
  $('btnPauseDownload').textContent = t('btnPause');
  $('btnRepairFiles').textContent = t('btnRepair');
  $('btnBack4').textContent = t('backBtn');
  $('btnNext4').textContent = t('btnNext4');

  $('s5Kicker').textContent = t('s5Kicker');
  $('s5Title').textContent = t(state.portInstalled ? 's5TitleDone' : 's5Title');
  $('s5Lead').textContent = t(state.portInstalled ? 's5LeadDone' : 's5Lead');
  if (state.portInstalled) {
    $('portStageTitle').textContent = t('portReadyTitle');
    $('portStageDesc').textContent = t('portReadyDesc');
  }
  $('lblSumGame').textContent = t('lblLayoutGame');
  $('lblSumPort').textContent = t('lblLayoutPort');
  $('btnRetryPort').textContent = t('portRetry');
  $('btnCloseSetup').textContent = t('btnCloseSetup');
  $('btnLaunchPort').textContent = t('btnLaunchPort');

  $('cardEn').classList.toggle('is-selected', state.lang === 'en');
  $('cardAr').classList.toggle('is-selected', state.lang === 'ar');

  if (state.wizard?.hasCachedActivation && state.wizard?.cachedCodePrefix && !$('inputCode').value.trim()) {
    setBanner('activationStatus', t('cachedReady', { prefix: `${state.wizard.cachedCodePrefix}-****` }), 'ok');
  } else if (!state.wizard?.hasCachedActivation && state.wizard?.cachedCodePrefix && !$('inputCode').value.trim()) {
    setBanner('activationStatus', t('legacyReceiptRefresh', { prefix: `${state.wizard.cachedCodePrefix}-****` }));
  }
  if (state.setupUpdate?.updateAvailable) {
    $('txtSetupUpdate').textContent = t('updateSetup', { ver: state.setupUpdate.latestVersion });
  }
  updateAudioButtonUi();
  updateDownloadButtons();
  renderDriveCards();
}

function goStep(n) {
  state.step = n;
  for (let i = 1; i <= 5; i++) {
    const sec = $(`step-${i}`);
    if (sec) sec.hidden = i !== n;
  }
  for (const li of document.querySelectorAll('#stepperRail .rail-step')) {
    const s = Number(li.dataset.step);
    li.classList.toggle('is-active', s === n);
    li.classList.toggle('is-done', s < n);
  }
  if (n === 2) void refreshPreflightAndDrives();
  if (n === 4) {
    $('dlTargetPath').textContent = state.selectedGameDir;
    updateDownloadButtons();
  }
  if (n === 5 && !state.portInstalled && !state.portInstalling) {
    void installPortStep();
  }
}

function setBanner(id, msg, kind = '') {
  const el = $(id);
  if (!el) return;
  if (!msg) {
    el.hidden = true;
    el.textContent = '';
    el.className = 'status-banner';
    return;
  }
  el.hidden = false;
  el.textContent = msg;
  el.className = `status-banner${kind ? ' ' + kind : ''}`;
}

function formatGb(bytes) {
  return (bytes / (1024 * 1024 * 1024)).toFixed(1);
}

function renderDriveCards() {
  const grid = $('driveGrid');
  if (!grid) return;
  if (!state.drives.length) {
    grid.innerHTML = '';
    return;
  }
  grid.innerHTML = '';
  for (const d of state.drives) {
    const card = document.createElement('button');
    card.type = 'button';
    const selected = state.selectedGameDir.toLowerCase() === d.gameDir.toLowerCase();
    const isHdd = d.driveKind === 'hdd' || d.isSsd === false;
    const disabled = !d.isNtfs || isHdd || !d.enoughSpace;
    card.className = `drive-card${selected ? ' is-selected' : ''}${disabled ? ' is-disabled' : ''}`;

    const freeGb = formatGb(d.freeBytes);
    const kindTag = d.driveKind === 'ssd' ? t('driveSsdBadge') : d.driveKind === 'hdd' ? t('driveHddBadge') : '';
    let badgeText = '';
    let badgeClass = '';
    if (d.driveKind === 'hdd') {
      badgeText = t('driveHdd');
      badgeClass = ' bad';
    } else if (!d.isNtfs) {
      badgeText = t('driveFat32');
      badgeClass = ' bad';
    } else if (!d.isSsd) {
      badgeText = t('driveHdd');
      badgeClass = ' bad';
    } else if (d.hasExistingGame) {
      badgeText = t('driveExisting');
      badgeClass = ' existing';
    } else if (!d.enoughSpace) {
      badgeText = t('driveTooSmall');
      badgeClass = ' bad';
    } else if (d.recommended) {
      badgeText = t('driveRecommended');
    }

    card.innerHTML = `
      <div class="drive-top">
        <span class="drive-name">${d.letter}\\ ${d.label ? `(${d.label})` : ''}</span>
        ${badgeText ? `<span class="drive-badge${badgeClass}">${badgeText}</span>` : ''}
      </div>
      <span class="drive-meta">${t('driveFree', { gb: freeGb })}${kindTag ? ` · ${kindTag}` : ''} · ${d.filesystem}</span>
    `;
    card.addEventListener('click', () => {
      state.selectedGameDir = d.gameDir;
      state.selectedPortDir = d.portDir;
      updateLayoutPreview();
      renderDriveCards();
      void runPreflightForSelected();
    });
    grid.appendChild(card);
  }
}

function updateLayoutPreview() {
  $('previewGameDir').textContent = state.selectedGameDir;
  $('previewPortDir').textContent = state.selectedPortDir;
}

async function runPreflightForSelected() {
  const strip = $('pcChecksStrip');
  const nextBtn = $('btnNext2');
  nextBtn.disabled = true;
  if (!state.selectedGameDir) return;
  try {
    const manifestUrl = state.wizard?.defaultManifestUrl || 'https://cdn.dukkangames.com/data/data-manifest.json';
    const report = await invoke('run_preflight', {
      manifestUrl,
      targetDir: state.selectedGameDir,
    });
    strip.innerHTML = '';
    const visibleChecks = report.checks.filter(
      (x) =>
        ['os', 'gpu', 'driver', 'ram', 'cpu', 'vcpp', 'drive_type', 'disk_space'].includes(x.id) ||
        (x.id === 'filesystem' && x.level !== 'green')
    );
    for (const c of visibleChecks) {
      const div = document.createElement('div');
      const cls = c.level === 'green' ? 'ok' : c.level === 'yellow' ? 'warn' : 'bad';
      div.className = `check-pill ${cls}`;
      const title = state.lang === 'ar' ? c.titleAr : c.titleEn;
      const span = document.createElement('span');
      span.textContent = title;
      div.appendChild(span);
      if (c.actionKind === 'install_vcpp') {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'pill-action';
        btn.textContent = t('installVcppBtn');
        btn.addEventListener('click', async () => {
          btn.disabled = true;
          try {
            const res = await invoke('install_vcpp_runtime');
            setBanner('preflightStatus', state.lang === 'ar' ? res.messageAr : res.messageEn, res.ok ? 'ok' : 'err');
            await runPreflightForSelected();
          } catch (err) {
            setBanner('preflightStatus', String(err), 'err');
          } finally {
            btn.disabled = false;
          }
        });
        div.appendChild(btn);
      } else if (c.actionKind === 'open_driver' && c.actionUrl) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'pill-action';
        btn.textContent = (state.lang === 'ar' ? c.actionLabelAr : c.actionLabelEn) || t('downloadDriverBtn');
        btn.addEventListener('click', () => invoke('open_external_url', { url: c.actionUrl }));
        div.appendChild(btn);
      }
      strip.appendChild(div);
    }

    const blocking = report.checks.find((c) => c.level === 'red');
    if (blocking) {
      state.preflightOk = false;
      setBanner('preflightStatus', state.lang === 'ar' ? blocking.detailAr : blocking.detailEn, 'err');
      const banner = $('preflightStatus');
      if (blocking.actionUrl && banner) {
        const linkBtn = document.createElement('button');
        linkBtn.type = 'button';
        linkBtn.className = 'link-subtle';
        linkBtn.style.marginInlineStart = '8px';
        const label = (state.lang === 'ar' ? blocking.actionLabelAr : blocking.actionLabelEn) || 'Download ↗';
        linkBtn.textContent = `${label} ↗`;
        linkBtn.addEventListener('click', () => invoke('open_external_url', { url: blocking.actionUrl }));
        banner.appendChild(document.createTextNode(' '));
        banner.appendChild(linkBtn);
      }
      if (banner) {
        const recheckBtn = document.createElement('button');
        recheckBtn.type = 'button';
        recheckBtn.className = 'link-subtle';
        recheckBtn.style.marginInlineStart = '10px';
        recheckBtn.textContent = t('recheckPcBtn');
        recheckBtn.addEventListener('click', () => void refreshPreflightAndDrives());
        banner.appendChild(document.createTextNode(' '));
        banner.appendChild(recheckBtn);
      }
    } else {
      state.preflightOk = Boolean(report.canProceed);
      setBanner('preflightStatus', '');
    }
    nextBtn.disabled = !state.preflightOk;
  } catch (err) {
    state.preflightOk = false;
    setBanner('preflightStatus', String(err), 'err');
  }
}

async function refreshPreflightAndDrives() {
  $('pcChecksStrip').innerHTML = `<div class="check-pill">${t('checkingPc')}</div>`;
  try {
    if (!state.manifest) {
      const manifestUrl = state.wizard?.defaultManifestUrl || 'https://cdn.dukkangames.com/data/data-manifest.json';
      state.manifest = await invoke('fetch_manifest_info', { manifestUrl }).catch(() => null);
    }
    const reqBytes = state.manifest?.totalBytes || 0;
    const drives = await invoke('list_drives', { requiredBytes: reqBytes });
    state.drives = drives || [];
    const pickBest = drives.find((d) => d.recommended) || drives.find((d) => d.isSsd) || drives[0];
    if (!state.selectedGameDir && pickBest) {
      state.selectedGameDir = pickBest.gameDir;
      state.selectedPortDir = pickBest.portDir;
    } else if (state.selectedGameDir) {
      const selectedDrive = drives.find((d) => d.gameDir.toLowerCase() === state.selectedGameDir.toLowerCase());
      if (selectedDrive && !selectedDrive.isSsd && pickBest && pickBest.isSsd) {
        state.selectedGameDir = pickBest.gameDir;
        state.selectedPortDir = pickBest.portDir;
      } else {
        const layout = await invoke('derive_target_layout', { selectedPath: state.selectedGameDir });
        state.selectedGameDir = layout.gameDir;
        state.selectedPortDir = layout.portDir;
      }
    }
    updateLayoutPreview();
    renderDriveCards();
    await runPreflightForSelected();
    if (drives.length && !drives.some((d) => d.isSsd && d.enoughSpace && d.isNtfs) && state.preflightOk === false) {
      const curBanner = $('preflightStatus')?.textContent?.trim();
      if (!curBanner) setBanner('preflightStatus', t('noSsdFlag'), 'err');
    }
  } catch (err) {
    setBanner('preflightStatus', String(err), 'err');
  }
}

function updateDownloadButtons() {
  const startBtn = $('btnStartDownload');
  const pauseBtn = $('btnPauseDownload');
  const repairBtn = $('btnRepairFiles');
  const nextBtn = $('btnNext4');

  if (state.downloading) {
    startBtn.hidden = true;
    pauseBtn.hidden = false;
    repairBtn.hidden = true;
    nextBtn.hidden = true;
    $('btnBack4').disabled = true;
  } else if (state.downloadDone) {
    startBtn.hidden = true;
    pauseBtn.hidden = true;
    repairBtn.hidden = true;
    nextBtn.hidden = false;
    $('btnBack4').disabled = false;
  } else {
    startBtn.hidden = false;
    startBtn.textContent = state.downloadPaused ? t('btnResume') : t('btnDownload');
    pauseBtn.hidden = true;
    $('btnBack4').disabled = false;
  }
}

function handleProgressEvent(ev) {
  const total = ev.totalBytes || 0;
  const done = ev.bytesDone || 0;
  const rawPct = total > 0 ? Math.round((done / total) * 100) : 0;
  const pct = ev.stage === 'error' ? Math.min(99, Math.max(0, Math.floor((done / (total || 1)) * 100))) : Math.min(100, rawPct);
  $('dlPctText').textContent = `${pct}%`;
  $('dlProgressFill').style.width = `${pct}%`;
  if (total > 0) {
    $('dlBytesText').textContent = `${formatGb(done)} / ${formatGb(total)} GB`;
  }
  const bps = ev.speedBps || 0;
  if (bps > 1024) {
    const mbps = (bps / (1024 * 1024)).toFixed(1);
    $('dlSpeedText').textContent = `${mbps} MB/s`;
  } else {
    $('dlSpeedText').textContent = '—';
  }
  if (ev.etaSeconds != null && ev.etaSeconds > 0) {
    $('dlEtaText').textContent =
      ev.etaSeconds >= 60
        ? t('dlEtaMinutes', { min: Math.ceil(ev.etaSeconds / 60) })
        : t('dlEtaSeconds', { sec: ev.etaSeconds });
  } else {
    $('dlEtaText').textContent = '';
  }
  if (ev.currentFile) {
    $('dlCurrentFile').textContent = ev.currentFile;
  }
}

async function runGameDownload() {
  state.downloading = true;
  state.downloadDone = false;
  $('btnRepairFiles').hidden = true;
  setBanner('downloadStatus', '');
  $('dlCurrentFile').textContent = t('dlStarting');
  updateDownloadButtons();
  audioCtrl.transitionToDownloadLoop();

  try {
    const manifestUrl = state.wizard?.defaultManifestUrl || 'https://cdn.dukkangames.com/data/data-manifest.json';
    const out = await invoke('start_game_download', {
      manifestUrl,
      targetDir: state.selectedGameDir,
      mode: 'full',
    });
    state.downloading = false;
    if (out.status === 'completed') {
      state.downloadDone = true;
      state.downloadPaused = false;
      $('dlPctText').textContent = '100%';
      $('dlProgressFill').style.width = '100%';
      $('dlEtaText').textContent = '';
      $('dlCurrentFile').textContent = t('dlComplete', { count: out.filesVerified });
      setBanner('downloadStatus', state.lang === 'ar' ? out.messageAr : out.messageEn, 'ok');
      audioCtrl.pauseDownloadLoop();
    } else if (out.status === 'paused_aborted') {
      state.downloadPaused = true;
      $('dlCurrentFile').textContent = t('dlPaused');
      setBanner('downloadStatus', state.lang === 'ar' ? out.messageAr : out.messageEn);
      audioCtrl.pauseDownloadLoop();
    } else {
      if (out.status === 'unauthorized' || out.verifyResult === 'unauthorized') {
        state.wizard.hasCachedActivation = false;
      }
      state.downloadPaused = true;
      $('btnRepairFiles').hidden = false;
      setBanner('downloadStatus', state.lang === 'ar' ? out.messageAr : out.messageEn, 'err');
      audioCtrl.pauseDownloadLoop();
    }
  } catch (err) {
    state.downloading = false;
    state.downloadPaused = true;
    $('btnRepairFiles').hidden = false;
    setBanner('downloadStatus', String(err), 'err');
    audioCtrl.pauseDownloadLoop();
  } finally {
    updateDownloadButtons();
  }
}

async function runRepairFiles() {
  state.downloading = true;
  $('btnRepairFiles').hidden = true;
  setBanner('downloadStatus', '');
  updateDownloadButtons();
  try {
    const manifestUrl = state.wizard?.defaultManifestUrl || 'https://cdn.dukkangames.com/data/data-manifest.json';
    const rep = await invoke('verify_or_repair_data', {
      manifestUrl,
      targetDir: state.selectedGameDir,
      refetchMissing: true,
    });
    state.downloading = false;
    if (rep.ok) {
      state.downloadDone = true;
      $('dlPctText').textContent = '100%';
      $('dlProgressFill').style.width = '100%';
      setBanner('downloadStatus', state.lang === 'ar' ? rep.messageAr : rep.messageEn, 'ok');
    } else {
      if (rep.authFailed) {
        state.wizard.hasCachedActivation = false;
      }
      $('btnRepairFiles').hidden = false;
      setBanner('downloadStatus', state.lang === 'ar' ? rep.messageAr : rep.messageEn, 'err');
    }
  } catch (err) {
    state.downloading = false;
    $('btnRepairFiles').hidden = false;
    setBanner('downloadStatus', String(err), 'err');
  } finally {
    updateDownloadButtons();
  }
}

async function installPortStep() {
  state.portInstalling = true;
  $('btnRetryPort').hidden = true;
  $('btnLaunchPort').disabled = true;
  setBanner('portStatusBanner', '');
  $('portStageTitle').textContent = t('portPreparing');
  $('portStageDesc').textContent = t('portDownloading');
  $('portProgressFill').style.width = '18%';

  try {
    const res = await invoke('install_port', {
      repo: state.wizard?.cachedReleaseRepo || state.wizard?.defaultPortRepo || 'Lhbsh12/dukkangames-port',
      minPortVersion: state.wizard?.cachedReleaseMinVersion || null,
      installDir: state.selectedPortDir,
      language: state.lang,
      gamePath: state.selectedGameDir,
      createShortcuts: true,
    });
    state.portInstalling = false;
    state.portInstalled = true;
    $('portProgressFill').style.width = '100%';
    $('s5Title').textContent = t('s5TitleDone');
    $('s5Lead').textContent = t('s5LeadDone');
    $('portStageTitle').textContent = t('portReadyTitle');
    $('portStageDesc').textContent = t('portReadyDesc');
    $('sumGamePath').textContent = state.selectedGameDir;
    $('sumPortPath').textContent = res.installDir || state.selectedPortDir;
    $('portSummaryBox').hidden = false;
    $('btnCloseSetup').hidden = false;
    $('btnLaunchPort').disabled = false;
  } catch (err) {
    state.portInstalling = false;
    $('btnRetryPort').hidden = false;
    setBanner('portStatusBanner', String(err), 'err');
  }
}

function wireEvents() {
  $('btnWinMin').addEventListener('click', () => void getCurrentWindow().minimize());
  $('btnWinClose').addEventListener('click', () => {
    audioCtrl.stopAll(100);
    void getCurrentWindow().close();
  });

  $('btnAudioToggle').addEventListener('click', async () => {
    state.audioMuted = !state.audioMuted;
    updateAudioButtonUi();
    audioCtrl.applyMute(state.audioMuted);
    try {
      await invoke('set_audio_muted', { muted: state.audioMuted });
    } catch {}
  });

  $('btnLangToggle').addEventListener('click', () => {
    state.lang = state.lang === 'ar' ? 'en' : 'ar';
    applyTranslations();
  });
  $('cardEn').addEventListener('click', () => {
    state.lang = 'en';
    applyTranslations();
  });
  $('cardAr').addEventListener('click', () => {
    state.lang = 'ar';
    applyTranslations();
  });

  $('btnSupportHeader').addEventListener('click', () => void invoke('open_external_url', { url: 'https://wa.me/962776473265' }));
  $('btnCodeWhatsApp').addEventListener('click', () => void invoke('open_external_url', { url: 'https://wa.me/962776473265' }));
  $('btnBuyCodeStep3').addEventListener('click', () => void invoke('open_external_url', { url: 'https://dukkangames.com/gta-vi' }));
  $('btnGuideHeader').addEventListener('click', () => void invoke('open_external_url', { url: 'https://dukkangames.com/launcher-guide' }));
  $('btnRecheckPc').addEventListener('click', () => void refreshPreflightAndDrives());

  $('btnNext1').addEventListener('click', () => goStep(2));
  $('btnBack2').addEventListener('click', () => goStep(1));
  $('btnNext2').addEventListener('click', () => {
    if (state.preflightOk) goStep(3);
    else setBanner('preflightStatus', t('driveSelectFirst'), 'err');
  });
  $('btnBack3').addEventListener('click', () => goStep(2));
  $('btnBack4').addEventListener('click', () => goStep(3));
  $('btnNext4').addEventListener('click', () => goStep(5));

  $('btnPasteCode').addEventListener('click', async () => {
    const clip = await invoke('read_clipboard_text').catch(() => null);
    if (clip?.text) {
      $('inputCode').value = clip.text;
    } else if (navigator.clipboard?.readText) {
      const txt = await navigator.clipboard.readText().catch(() => '');
      if (txt) $('inputCode').value = txt.trim();
    }
  });

  $('inputCode').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') $('btnActivate').click();
  });

  $('btnActivate').addEventListener('click', async () => {
    const raw = $('inputCode').value.trim();
    if (!raw && state.wizard?.hasCachedActivation) {
      goStep(4);
      return;
    }
    $('btnActivate').disabled = true;
    $('btnActivate').textContent = t('activatingBtn');
    setBanner('activationStatus', '');
    $('btnCodeWhatsApp').hidden = true;
    try {
      const res = await invoke('activate_code', { code: raw });
      if (res.ok) {
        state.wizard.hasCachedActivation = true;
        if (res.codePrefix) state.wizard.cachedCodePrefix = res.codePrefix;
        if (res.release?.repo) state.wizard.cachedReleaseRepo = res.release.repo;
        if (res.release?.minVersion) state.wizard.cachedReleaseMinVersion = res.release.minVersion;
        setBanner('activationStatus', state.lang === 'ar' ? res.messageAr : res.messageEn, 'ok');
        setTimeout(() => goStep(4), 450);
      } else {
        setBanner('activationStatus', state.lang === 'ar' ? res.messageAr : res.messageEn, 'err');
        if (res.statusCode === 409) $('btnCodeWhatsApp').hidden = false;
      }
    } catch (err) {
      setBanner('activationStatus', String(err), 'err');
    } finally {
      $('btnActivate').disabled = false;
      $('btnActivate').textContent = t('activateBtn');
    }
  });

  $('btnBrowseCustom').addEventListener('click', async () => {
    const chosen = await open({ directory: true, multiple: false }).catch(() => null);
    if (typeof chosen === 'string' && chosen.trim()) {
      const layout = await invoke('derive_target_layout', { selectedPath: chosen });
      state.selectedGameDir = layout.gameDir;
      state.selectedPortDir = layout.portDir;
      updateLayoutPreview();
      renderDriveCards();
      await runPreflightForSelected();
    }
  });

  $('btnStartDownload').addEventListener('click', () => void runGameDownload());
  $('btnPauseDownload').addEventListener('click', () => void invoke('cancel_game_download'));
  $('btnRepairFiles').addEventListener('click', () => void runRepairFiles());
  $('btnRetryPort').addEventListener('click', () => void installPortStep());

  $('btnCloseSetup').addEventListener('click', async () => {
    const btn = $('btnCloseSetup');
    btn.disabled = true;
    audioCtrl.stopAll(150);
    try {
      await invoke('finalize_port_config', {
        language: state.lang,
        gamePath: state.selectedGameDir,
        launchNow: false,
        portDir: state.selectedPortDir,
      });
    } catch {}
    await getCurrentWindow().close();
  });

  $('btnLaunchPort').addEventListener('click', async () => {
    const btn = $('btnLaunchPort');
    btn.disabled = true;
    audioCtrl.stopAll(200);
    try {
      await invoke('finalize_port_config', {
        language: state.lang,
        gamePath: state.selectedGameDir,
        launchNow: true,
        portDir: state.selectedPortDir,
      });
      await getCurrentWindow().close();
    } catch (err) {
      btn.disabled = false;
      setBanner('portStatusBanner', String(err), 'err');
    }
  });

  $('btnSetupUpdate').addEventListener('click', async () => {
    const btn = $('btnSetupUpdate');
    btn.disabled = true;
    $('txtSetupUpdate').textContent = t('updatingSetup');
    try {
      await invoke('install_setup_update');
    } catch (err) {
      btn.disabled = false;
      $('txtSetupUpdate').textContent = t('updateSetup', { ver: state.setupUpdate?.latestVersion || '' });
      const stepBanners = { 2: 'preflightStatus', 3: 'activationStatus', 4: 'downloadStatus', 5: 'portStatusBanner' };
      if (!stepBanners[state.step]) goStep(2);
      setBanner(stepBanners[state.step] || 'preflightStatus', String(err), 'err');
    }
  });
}

const DESIGN_WIDTH = 960;
const DESIGN_HEIGHT = 600;
let appliedZoom = 1;
let zoomSyncInFlight = false;
let zoomSyncPending = false;

async function syncViewportScale() {
  if (zoomSyncInFlight) {
    zoomSyncPending = true;
    return;
  }
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  if (!vw || !vh) return;
  const baseW = vw * appliedZoom;
  const baseH = vh * appliedZoom;
  const rawScale = Math.min(1, baseW / DESIGN_WIDTH, baseH / DESIGN_HEIGHT);
  const target =
    baseW >= DESIGN_WIDTH - 2 && baseH >= DESIGN_HEIGHT - 2
      ? 1
      : Math.max(0.5, Math.min(1, Math.floor(rawScale * 1000) / 1000));
  if (Math.abs(target - appliedZoom) < 0.005) return;

  const prev = appliedZoom;
  appliedZoom = target;
  zoomSyncInFlight = true;
  try {
    await invoke('set_webview_zoom', { factor: target });
  } catch {
    appliedZoom = prev;
    document.documentElement.style.zoom = String(target);
    appliedZoom = target;
  } finally {
    zoomSyncInFlight = false;
    if (zoomSyncPending) {
      zoomSyncPending = false;
      window.requestAnimationFrame(() => void syncViewportScale());
    }
  }
}

async function init() {
  void syncViewportScale();
  window.addEventListener('resize', () => void syncViewportScale());
  window.setTimeout(() => void syncViewportScale(), 120);

  await loadLocales();
  state.wizard = await invoke('get_initial_state');
  state.lang = state.wizard?.detectedLocale === 'ar' ? 'ar' : 'en';
  state.audioMuted = Boolean(state.wizard?.audioMuted);
  if (state.wizard?.setupVersion) {
    $('versionPill').textContent = `v${state.wizard.setupVersion}`;
  }
  state.selectedGameDir = state.wizard?.defaultGameDataDir || '';
  state.selectedPortDir = state.wizard?.defaultPortDir || '';

  applyTranslations();
  wireEvents();
  goStep(1);
  audioCtrl.startOpeningTrack();

  await listen('game-download-progress', (ev) => {
    handleProgressEvent(ev.payload);
  });

  await listen('port-install-progress', (ev) => {
    const stage = ev.payload?.stage || '';
    if (stage === 'downloading_port' && ev.payload.totalBytes > 0) {
      const pct = Math.min(82, 20 + Math.round((ev.payload.bytesDownloaded / ev.payload.totalBytes) * 62));
      $('portProgressFill').style.width = `${pct}%`;
      $('portStageDesc').textContent = t('portDownloading');
    } else if (stage === 'extracting') {
      $('portProgressFill').style.width = '90%';
      $('portStageDesc').textContent = t('portExtracting');
    }
  });

  // Check for newer verified DukkanGamesLauncher release non-blockingly
  void invoke('check_setup_update')
    .then((info) => {
      if (info?.updateAvailable && info.verifiedSignature) {
        state.setupUpdate = info;
        $('txtSetupUpdate').textContent = t('updateSetup', { ver: info.latestVersion });
        $('btnSetupUpdate').hidden = false;
      }
    })
    .catch(() => {});
}

void init();
