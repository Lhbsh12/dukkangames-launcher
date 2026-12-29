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
  hasExistingGameFiles: false,
  userPickedFolder: false,
  preflightOk: false,
  rebarEligible: true,
  downloading: false,
  downloadPaused: false,
  downloadDone: false,
  portInstalled: false,
  portInstalledCompat: false,
  portInstalling: false,
  bridgePreflight: null,
  bridgeAccepted: false,
  bridgeDeclined: false,
  bridgeCountdownTimer: null,
  bridgeSecondsLeft: 5,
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

/* ============================================================================
 * Two-Track Soundtrack Controller
 * 1) Opening Setup Track (`theme-setup.mp3`): plays ONCE on launch at soft vol
 * 2) When Step 4 download starts -> fades Track 1 cleanly -> crossfades into
 *    looped soft `theme-download-loop.ogg` -> stops cleanly on finish/launch
 * ============================================================================ */
const VOL_SETUP = 0.24;
const VOL_CHASE = 0.18;

const audioCtrl = {
  intro: null,
  chase: null,
  introPlayed: false,
  phase: 'idle', // 'idle' | 'intro' | 'download' | 'stopped'
  fadeTimers: new Set(),

  ensureIntro() {
    if (!this.intro) {
      this.intro = new Audio('assets/theme-setup.mp3');
      this.intro.preload = 'auto';
      this.intro.loop = false;
      this.intro.volume = 0;
    }
    return this.intro;
  },

  ensureChase() {
    if (!this.chase) {
      this.chase = new Audio('assets/theme-download-loop.ogg');
      this.chase.preload = 'auto';
      this.chase.loop = true;
      this.chase.volume = 0;
    }
    return this.chase;
  },

  clearFades() {
    for (const id of this.fadeTimers) clearInterval(id);
    this.fadeTimers.clear();
  },

  fadeElement(el, targetVol, ms, pauseOnZero = false, onDone = null) {
    if (!el) return;
    const startVol = el.volume;
    const steps = 12;
    let step = 0;
    const timer = setInterval(() => {
      step++;
      const frac = Math.min(1, step / steps);
      el.volume = Math.max(0, Math.min(1, startVol + (targetVol - startVol) * frac));
      if (frac >= 1) {
        clearInterval(timer);
        this.fadeTimers.delete(timer);
        if (pauseOnZero && targetVol === 0) {
          el.pause();
        }
        if (onDone) onDone();
      }
    }, Math.max(25, Math.round(ms / steps)));
    this.fadeTimers.add(timer);
  },

  startOpeningTrack() {
    if (state.audioMuted || this.introPlayed || this.phase !== 'idle') return;
    const el = this.ensureIntro();
    this.phase = 'intro';
    el.volume = 0;
    el.play()
      .then(() => {
        this.introPlayed = true;
        this.fadeElement(el, VOL_SETUP, 1200, false);
      })
      .catch(() => {
        this.phase = 'idle';
        const resume = () => {
          window.removeEventListener('pointerdown', resume, true);
          window.removeEventListener('keydown', resume, true);
          if (!state.audioMuted && !this.introPlayed && this.phase === 'idle') {
            this.startOpeningTrack();
          }
        };
        window.addEventListener('pointerdown', resume, true);
        window.addEventListener('keydown', resume, true);
      });
  },

  transitionToDownloadLoop() {
    this.clearFades();
    this.phase = 'download';
    const beginChase = () => {
      if (state.audioMuted || this.phase !== 'download') return;
      const chase = this.ensureChase();
      chase.volume = 0;
      chase.play()
        .then(() => {
          this.fadeElement(chase, VOL_CHASE, 1400, false);
        })
        .catch(() => {});
    };

    if (this.intro && !this.intro.paused) {
      this.fadeElement(this.intro, 0, 1400, true, beginChase);
    } else {
      beginChase();
    }
  },

  pauseDownloadLoop() {
    if (this.chase && !this.chase.paused) {
      this.fadeElement(this.chase, 0, 500, true);
    }
  },

  stopAll(ms = 600) {
    this.clearFades();
    this.phase = 'stopped';
    if (this.intro && !this.intro.paused) this.fadeElement(this.intro, 0, ms, true);
    if (this.chase && !this.chase.paused) this.fadeElement(this.chase, 0, ms, true);
  },

  applyMute(muted) {
    this.clearFades();
    if (muted) {
      if (this.intro && !this.intro.paused) this.fadeElement(this.intro, 0, 260, true);
      if (this.chase && !this.chase.paused) this.fadeElement(this.chase, 0, 260, true);
    } else if (this.phase === 'download' && state.downloading) {
      const chase = this.ensureChase();
      chase.volume = 0;
      chase.play().then(() => this.fadeElement(chase, VOL_CHASE, 600, false)).catch(() => {});
    } else if (!this.introPlayed && this.phase === 'idle') {
      this.startOpeningTrack();
    } else if (this.phase === 'intro' && this.intro && this.intro.paused && this.intro.currentTime < this.intro.duration) {
      this.intro.volume = 0;
      this.intro.play().then(() => this.fadeElement(this.intro, VOL_SETUP, 500, false)).catch(() => {});
    }
  },
};

function updateAudioButtonUi() {
  const btn = $('btnAudioToggle');
  $('icoAudioOn').toggleAttribute('hidden', state.audioMuted);
  $('icoAudioOff').toggleAttribute('hidden', !state.audioMuted);
  btn.classList.toggle('is-muted', state.audioMuted);
  btn.setAttribute('aria-pressed', String(state.audioMuted));
  btn.title = state.audioMuted ? t('unmuteMusic') : t('muteMusic');
}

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
    $('dlCurrentFile').textContent = state.hasExistingGameFiles ? t('dlExistingReady') : t('dlReady');
  }
  $('btnVerifyExisting').textContent = t('btnVerifyExisting');
  $('btnPauseDownload').textContent = t('btnPause');
  $('btnRepairFiles').textContent = t('btnRepair');
  $('btnBack4').textContent = t('backBtn');
  $('btnNext4').textContent = t('btnNext4');

  $('s5Kicker').textContent = t('s5Kicker');
  $('s5Title').textContent = t(state.portInstalled ? 's5TitleDone' : 's5Title');
  $('s5Lead').textContent = t(state.portInstalled ? 's5LeadDone' : 's5Lead');
  if (state.portInstalled) {
    $('portStageTitle').textContent = t('portReadyTitle');
    $('portStageDesc').textContent = state.portInstalledCompat ? t('portReadyDescCompat') : t('portReadyDesc');
  } else if (state.bridgeDeclined && state.bridgePreflight) {
    const fromVer = state.bridgePreflight.existingVersion || '0.8.4';
    $('portStageTitle').textContent = t('bridgeStayedTitle', { from: fromVer });
    $('portStageDesc').textContent = t('bridgeStayedDesc');
    setBanner('portStatusBanner', t('bridgeStayedNotice', { from: fromVer }), 'ok');
  }
  $('lblSumGame').textContent = t('lblLayoutGame');
  $('lblSumPort').textContent = t('lblLayoutPort');
  $('btnRetryPort').textContent = t('portRetry');
  $('btnCloseSetup').textContent = t('btnCloseSetup');
  $('btnLaunchPort').textContent = t('btnLaunchPort');

  if ($('bridgeUpgradeModal')?.open && state.bridgePreflight) {
    renderBridgeModal();
  }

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
    if (state.hasExistingGameFiles && !state.downloadDone && !state.downloading) {
      $('dlCurrentFile').textContent = t('dlExistingReady');
    }
    updateDownloadButtons();
  }
  if (n === 5 && !state.portInstalled && !state.portInstalling) {
    void enterStep5();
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
      if (state.selectedGameDir.toLowerCase() !== d.gameDir.toLowerCase()) {
        state.userPickedFolder = true;
        state.selectedPortDir = d.portDir;
        state.bridgeAccepted = false;
        state.bridgeDeclined = false;
      } else if (state.userPickedFolder || !state.wizard?.detectedPortDir) {
        state.selectedPortDir = d.portDir;
      }
      state.selectedGameDir = d.gameDir;
      state.hasExistingGameFiles = Boolean(d.hasExistingGame);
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
        ['os', 'gpu', 'driver', 'rebar', 'ram', 'cpu', 'vcpp', 'drive_type', 'disk_space'].includes(x.id) ||
        (x.id === 'filesystem' && x.level !== 'green')
    );
    state.rebarEligible = Boolean(report.rebar?.eligible);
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
      } else if (c.actionKind === 'auto_enable_rebar') {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'pill-action';
        btn.textContent = (state.lang === 'ar' ? c.actionLabelAr : c.actionLabelEn) || t('rebarAutoEnableBtn');
        btn.addEventListener('click', async () => {
          btn.disabled = true;
          try {
            const status = await invoke('auto_enable_rebar');
            state.rebarEligible = Boolean(status?.eligible);
            setBanner(
              'preflightStatus',
              status?.eligible ? t('rebarNowReady') : t('compatAutoSelected'),
              'ok'
            );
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
      state.selectedPortDir = (!state.userPickedFolder && state.wizard?.detectedPortDir) || pickBest.portDir;
      state.hasExistingGameFiles = Boolean(pickBest.hasExistingGame);
    } else if (state.selectedGameDir) {
      const selectedDrive = drives.find((d) => d.gameDir.toLowerCase() === state.selectedGameDir.toLowerCase());
      if (selectedDrive && !selectedDrive.isSsd && pickBest && pickBest.isSsd) {
        state.selectedGameDir = pickBest.gameDir;
        state.selectedPortDir = (!state.userPickedFolder && state.wizard?.detectedPortDir) || pickBest.portDir;
        state.hasExistingGameFiles = Boolean(pickBest.hasExistingGame);
      } else {
        const layout = await invoke('derive_target_layout', { selectedPath: state.selectedGameDir });
        state.selectedGameDir = layout.gameDir;
        state.selectedPortDir = (!state.userPickedFolder && state.wizard?.detectedPortDir) || layout.portDir;
        state.hasExistingGameFiles = Boolean(layout.hasExistingGameFiles);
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
  const verifyBtn = $('btnVerifyExisting');
  const pauseBtn = $('btnPauseDownload');
  const repairBtn = $('btnRepairFiles');
  const nextBtn = $('btnNext4');

  if (state.downloading) {
    startBtn.hidden = true;
    verifyBtn.hidden = true;
    pauseBtn.hidden = false;
    repairBtn.hidden = true;
    nextBtn.hidden = true;
    $('btnBack4').disabled = true;
  } else if (state.downloadDone) {
    startBtn.hidden = true;
    verifyBtn.hidden = true;
    pauseBtn.hidden = true;
    repairBtn.hidden = true;
    nextBtn.hidden = false;
    nextBtn.disabled = false;
    $('btnBack4').disabled = false;
  } else {
    startBtn.hidden = false;
    startBtn.textContent = state.downloadPaused ? t('btnResume') : t('btnDownload');
    verifyBtn.hidden = !state.hasExistingGameFiles;
    pauseBtn.hidden = true;
    nextBtn.hidden = !state.hasExistingGameFiles;
    nextBtn.disabled = !state.hasExistingGameFiles;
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

async function runVerifyExistingFiles() {
  state.downloading = true;
  $('btnRepairFiles').hidden = true;
  setBanner('downloadStatus', '');
  $('dlCurrentFile').textContent = t('dlVerifyingExisting');
  updateDownloadButtons();
  try {
    const manifestUrl = state.wizard?.defaultManifestUrl || 'https://cdn.dukkangames.com/data/data-manifest.json';
    const res = await invoke('verify_existing_folder', {
      targetDir: state.selectedGameDir,
      manifestUrl,
    });
    state.downloading = false;
    if (res.ok) {
      state.downloadDone = true;
      state.downloadPaused = false;
      $('dlPctText').textContent = '100%';
      $('dlProgressFill').style.width = '100%';
      $('dlEtaText').textContent = '';
      $('dlCurrentFile').textContent =
        res.verified?.verifiedOk > 0
          ? t('dlComplete', { count: res.verified.verifiedOk })
          : t('dlExistingReady');
      setBanner('downloadStatus', state.lang === 'ar' ? res.messageAr : res.messageEn, 'ok');
    } else if (!res.cancelled) {
      if (res.verified?.missingUnrepaired > 0) {
        $('btnRepairFiles').hidden = false;
      }
      setBanner('downloadStatus', state.lang === 'ar' ? res.messageAr : res.messageEn, 'err');
    }
  } catch (err) {
    state.downloading = false;
    setBanner('downloadStatus', String(err), 'err');
  } finally {
    updateDownloadButtons();
  }
}

function clearBridgeCountdown() {
  if (state.bridgeCountdownTimer) {
    clearInterval(state.bridgeCountdownTimer);
    state.bridgeCountdownTimer = null;
  }
}

function updateBridgeAcceptButton() {
  const btn = $('btnBridgeAccept');
  if (!btn) return;
  const info = state.bridgePreflight;
  const toVer = info?.targetVersion || '1.0.0-dukkangames.1';
  if (state.bridgeSecondsLeft > 0) {
    btn.disabled = true;
    btn.textContent = t('bridgeAcceptCountdown', { sec: state.bridgeSecondsLeft });
  } else if (!info?.spaceOk) {
    btn.disabled = true;
    btn.textContent = t('bridgeAcceptBlocked');
  } else {
    btn.disabled = false;
    btn.textContent = t('bridgeAcceptBtn', { to: toVer });
  }
}

function renderBridgeModal() {
  const info = state.bridgePreflight;
  if (!info) return;
  const fromVer = info.existingVersion || '0.8.4';
  const toVer = info.targetVersion || '1.0.0-dukkangames.1';
  const rebar = info.rebar || { eligible: false, status: 'compat_only', needsDevMode: false, devModeEnabled: false };
  const isNativeReady = Boolean(rebar.eligible) && rebar.status === 'ready';
  const isDevModeNeeded =
    !isNativeReady &&
    (rebar.status === 'dev_mode_off' ||
      rebar.status === 'dev_mode_needed' ||
      (Boolean(rebar.needsDevMode) && !rebar.devModeEnabled));

  $('bridgeModalKicker').textContent = t('bridgeKicker');
  $('bridgeModalTitle').textContent = t('bridgeTitle', { from: fromVer, to: toVer });
  $('bridgeModalSub').textContent = t('bridgeSub', { from: fromVer, to: toVer });
  $('bridgeShaderWarnTitle').textContent = isNativeReady
    ? t('bridgeShaderWarnTitle')
    : t('bridgeShaderWarnTitleClassic');
  $('bridgeShaderWarnBody').textContent = isNativeReady
    ? t('bridgeShaderWarnBody')
    : t('bridgeShaderWarnBodyClassic', { from: fromVer });
  $('bridgeFeaturesTitle').textContent = t('bridgeFeaturesTitle');
  $('bridgeFeaturePerf').textContent = isNativeReady
    ? t('bridgeFeaturePerf')
    : t('bridgeFeaturePerfClassic');
  $('bridgeFeatureVisuals').textContent = isNativeReady
    ? t('bridgeFeatureVisuals')
    : t('bridgeFeatureVisualsClassic');
  $('bridgeSafeTitle').textContent = t('bridgeSafeTitle');
  $('bridgeSafeAssurance').textContent = t('bridgeSafeAssurance', { from: fromVer });
  $('bridgeSpaceLabel').textContent = isNativeReady
    ? t('bridgeSpaceLabel')
    : t('bridgeSpaceLabelClassic');
  $('btnBridgeRecheck').textContent = t('bridgeRecheckBtn');
  $('btnBridgeStay').textContent = t('bridgeStayBtn', { from: fromVer });

  const rebarBox = $('bridgeRebarBox');
  const rebarSteps = $('bridgeRebarSteps');
  const autoBtn = $('btnBridgeAutoRebar');
  const devBtn = $('btnBridgeDevSettings');
  $('btnBridgeRecheckRebar').textContent = t('bridgeRebarRecheckBtn');
  autoBtn.textContent = t('rebarAutoEnableBtn');
  devBtn.textContent = t('rebarOpenDevSettingsBtn');

  rebarBox.classList.toggle('is-blocked', false);
  if (isNativeReady) {
    $('bridgeRebarTitle').textContent = t('bridgeRebarReadyTitle');
    $('bridgeRebarBody').textContent = t('bridgeRebarReadyBody');
    rebarSteps.hidden = true;
    rebarSteps.innerHTML = '';
    autoBtn.hidden = true;
    devBtn.hidden = true;
  } else {
    $('bridgeRebarTitle').textContent = isDevModeNeeded
      ? t('bridgeRebarBlockedTitle')
      : t('bridgeCompatTitle');
    $('bridgeRebarBody').textContent = t(
      isDevModeNeeded ? 'bridgeRebarBodyDevMode' : 'bridgeCompatBody',
      { from: fromVer }
    );

    const steps = [];
    if (isDevModeNeeded) {
      steps.push(t('bridgeRebarStepDevMode'));
      steps.push(t('bridgeRebarStepRecheck'));
    } else {
      steps.push(t('bridgeRebarStepStay', { from: fromVer }));
    }
    rebarSteps.innerHTML = '';
    for (const s of steps) {
      const li = document.createElement('li');
      li.textContent = s;
      rebarSteps.appendChild(li);
    }
    rebarSteps.hidden = steps.length === 0;
    autoBtn.hidden = !isDevModeNeeded;
    devBtn.hidden = !isDevModeNeeded;
  }

  const card = $('bridgeSpaceCard');
  card.classList.toggle('is-low', !info.spaceOk);

  const sameDrive = info.portDriveLabel.toLowerCase() === info.cacheDriveLabel.toLowerCase();
  if (info.spaceOk) {
    $('bridgeSpaceDetail').textContent = sameDrive
      ? t('bridgeSpaceOk', {
          required: formatGb(info.portRequiredBytes),
          free: formatGb(info.portFreeBytes),
          drive: info.portDriveLabel,
        })
      : t('bridgeSpaceOkSplit', {
          portDrive: info.portDriveLabel,
          portFree: formatGb(info.portFreeBytes),
          portReq: formatGb(info.portRequiredBytes),
          cacheDrive: info.cacheDriveLabel,
          cacheFree: formatGb(info.cacheFreeBytes),
          cacheReq: formatGb(info.cacheRequiredBytes),
        });
  } else {
    const failDrive = info.failingDriveLabel || info.portDriveLabel;
    let failFree = info.portFreeBytes;
    let failReq = info.portRequiredBytes;
    if (failDrive.toLowerCase() === info.cacheDriveLabel.toLowerCase() && !sameDrive) {
      failFree = info.cacheFreeBytes;
      failReq = info.cacheRequiredBytes;
    } else if (failDrive.toLowerCase() === info.saveMirrorDriveLabel.toLowerCase() && info.saveMirrorRequiredBytes > 0) {
      failFree = info.saveMirrorFreeBytes;
      failReq = info.saveMirrorRequiredBytes;
    }
    $('bridgeSpaceDetail').textContent = t('bridgeSpaceLow', {
      drive: failDrive,
      free: formatGb(failFree),
      required: formatGb(failReq),
      shortage: formatGb(info.shortageBytes),
    });
  }

  const drivesWrap = $('bridgeSpaceDrives');
  drivesWrap.innerHTML = '';
  const entries = [
    { drive: info.portDriveLabel, free: info.portFreeBytes, req: info.portRequiredBytes },
  ];
  if (!sameDrive) {
    entries.push({ drive: info.cacheDriveLabel, free: info.cacheFreeBytes, req: info.cacheRequiredBytes });
  }
  if (
    info.saveMirrorRequiredBytes > 0 &&
    !entries.some((e) => e.drive.toLowerCase() === info.saveMirrorDriveLabel.toLowerCase())
  ) {
    entries.push({
      drive: info.saveMirrorDriveLabel,
      free: info.saveMirrorFreeBytes,
      req: info.saveMirrorRequiredBytes,
    });
  }
  for (const e of entries) {
    const chip = document.createElement('span');
    chip.className = `bridge-drive-chip${e.free < e.req ? ' bad' : ''}`;
    chip.textContent = t('bridgeSpaceDriveLine', {
      drive: e.drive,
      free: formatGb(e.free),
      required: formatGb(e.req),
    });
    drivesWrap.appendChild(chip);
  }

  updateBridgeAcceptButton();
}

function openBridgeUpgradeModal(info) {
  state.bridgePreflight = info;
  clearBridgeCountdown();
  state.bridgeSecondsLeft = Number(info.countdownSeconds || 5);
  renderBridgeModal();

  const dialog = $('bridgeUpgradeModal');
  if (!dialog.open) {
    dialog.showModal();
  }
  const bodyEl = $('bridgeDialogBody');
  if (bodyEl) bodyEl.scrollTop = 0;
  state.bridgeCountdownTimer = setInterval(() => {
    if (state.bridgeSecondsLeft > 0) {
      state.bridgeSecondsLeft -= 1;
      updateBridgeAcceptButton();
    }
    if (state.bridgeSecondsLeft <= 0) {
      clearBridgeCountdown();
    }
  }, 1000);
}

function handleBridgeStay() {
  clearBridgeCountdown();
  const dialog = $('bridgeUpgradeModal');
  if (dialog.open) dialog.close();
  state.bridgeDeclined = true;
  state.bridgeAccepted = false;
  state.portInstalling = false;
  const fromVer = state.bridgePreflight?.existingVersion || '0.8.4';
  $('portProgressFill').style.width = '0%';
  $('portStageTitle').textContent = t('bridgeStayedTitle', { from: fromVer });
  $('portStageDesc').textContent = t('bridgeStayedDesc');
  setBanner('portStatusBanner', t('bridgeStayedNotice', { from: fromVer }), 'ok');
  $('btnCloseSetup').hidden = false;
  $('btnRetryPort').hidden = false;
  $('btnLaunchPort').disabled = false;
}

async function enterStep5() {
  if (state.portInstalled || state.portInstalling) return;
  state.bridgeDeclined = false;
  $('btnRetryPort').hidden = true;
  $('btnCloseSetup').hidden = true;
  $('btnLaunchPort').disabled = true;
  setBanner('portStatusBanner', '');
  $('portStageTitle').textContent = t('portPreparing');
  $('portStageDesc').textContent = t('portDownloading');
  $('portProgressFill').style.width = '10%';

  if (!state.bridgeAccepted && state.selectedPortDir) {
    try {
      const minVer = String(state.wizard?.cachedReleaseMinVersion || '').replace(/^v/i, '');
      const targetHint = parseInt(minVer, 10) >= 1 ? state.wizard.cachedReleaseMinVersion : null;
      const preflight = await invoke('inspect_port_bridge_upgrade', {
        portDir: state.selectedPortDir,
        targetVersionHint: targetHint,
      });
      if (preflight?.rebar) {
        state.rebarEligible = Boolean(preflight.rebar.eligible);
      }
      if (preflight?.bridgeRequired) {
        openBridgeUpgradeModal(preflight);
        return;
      }
    } catch {}
  }

  await installPortStep();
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
      preferV1: true,
    });
    state.portInstalling = false;
    state.portInstalled = true;
    state.portInstalledCompat = !Boolean(state.rebarEligible);
    $('portProgressFill').style.width = '100%';
    $('s5Title').textContent = t('s5TitleDone');
    $('s5Lead').textContent = t('s5LeadDone');
    $('portStageTitle').textContent = t('portReadyTitle');
    $('portStageDesc').textContent = state.portInstalledCompat ? t('portReadyDescCompat') : t('portReadyDesc');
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
      state.userPickedFolder = true;
      state.selectedGameDir = layout.gameDir;
      state.selectedPortDir = layout.portDir;
      state.hasExistingGameFiles = Boolean(layout.hasExistingGameFiles);
      state.bridgeAccepted = false;
      state.bridgeDeclined = false;
      updateLayoutPreview();
      renderDriveCards();
      await runPreflightForSelected();
    }
  });

  $('btnStartDownload').addEventListener('click', () => void runGameDownload());
  $('btnVerifyExisting').addEventListener('click', () => void runVerifyExistingFiles());
  $('btnPauseDownload').addEventListener('click', () => void invoke('cancel_game_download'));
  $('btnRepairFiles').addEventListener('click', () => void runRepairFiles());
  $('btnRetryPort').addEventListener('click', () => void enterStep5());

  const recheckBridgePreflight = async () => {
    const minVer = String(state.wizard?.cachedReleaseMinVersion || '').replace(/^v/i, '');
    const targetHint = parseInt(minVer, 10) >= 1 ? state.wizard.cachedReleaseMinVersion : null;
    const preflight = await invoke('inspect_port_bridge_upgrade', {
      portDir: state.selectedPortDir,
      targetVersionHint: targetHint,
    });
    state.bridgePreflight = preflight;
    state.rebarEligible = Boolean(preflight?.rebar?.eligible);
    renderBridgeModal();
  };

  $('btnBridgeRecheck').addEventListener('click', async () => {
    const btn = $('btnBridgeRecheck');
    btn.disabled = true;
    try {
      await recheckBridgePreflight();
    } catch {} finally {
      btn.disabled = false;
    }
  });

  $('btnBridgeRecheckRebar').addEventListener('click', async () => {
    const btn = $('btnBridgeRecheckRebar');
    btn.disabled = true;
    try {
      await recheckBridgePreflight();
    } catch {} finally {
      btn.disabled = false;
    }
  });

  $('btnBridgeAutoRebar').addEventListener('click', async () => {
    const btn = $('btnBridgeAutoRebar');
    btn.disabled = true;
    try {
      await invoke('auto_enable_rebar');
      await recheckBridgePreflight();
    } catch {} finally {
      btn.disabled = false;
    }
  });

  $('btnBridgeDevSettings').addEventListener('click', () => {
    void invoke('open_dev_settings').catch(() => {});
  });

  $('btnBridgeStay').addEventListener('click', () => handleBridgeStay());
  $('bridgeUpgradeModal').addEventListener('cancel', (e) => {
    e.preventDefault();
    handleBridgeStay();
  });
  $('btnBridgeAccept').addEventListener('click', () => {
    if (state.bridgeSecondsLeft > 0 || !state.bridgePreflight?.spaceOk) {
      return;
    }
    clearBridgeCountdown();
    state.bridgeAccepted = true;
    state.bridgeDeclined = false;
    const dialog = $('bridgeUpgradeModal');
    if (dialog.open) dialog.close();
    void installPortStep();
  });

  $('btnCloseSetup').addEventListener('click', async () => {
    const btn = $('btnCloseSetup');
    btn.disabled = true;
    audioCtrl.stopAll(150);
    if (!state.bridgeDeclined || state.portInstalled) {
      try {
        await invoke('finalize_port_config', {
          language: state.lang,
          gamePath: state.selectedGameDir,
          launchNow: false,
          portDir: state.selectedPortDir,
        });
      } catch {}
    }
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
        preserveExistingConfig: Boolean(state.bridgeDeclined && !state.portInstalled),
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
  state.selectedPortDir = state.wizard?.detectedPortDir || state.wizard?.defaultPortDir || '';
  state.hasExistingGameFiles = Boolean(state.wizard?.hasExistingGameFiles);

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
