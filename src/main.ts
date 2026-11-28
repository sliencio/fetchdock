import { getVersion } from '@tauri-apps/api/app';
import { Channel, invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import arrow from 'lucide/icons/arrow-up-right.svg?raw';
import check from 'lucide/icons/check.svg?raw';
import chevron from 'lucide/icons/chevron-right.svg?raw';
import download from 'lucide/icons/download.svg?raw';
import folder from 'lucide/icons/folder.svg?raw';
import github from 'lucide/icons/github.svg?raw';
import linkIcon from 'lucide/icons/link-2.svg?raw';
import layers from 'lucide/icons/layers-3.svg?raw';
import packageIcon from 'lucide/icons/package.svg?raw';
import plus from 'lucide/icons/plus.svg?raw';
import refresh from 'lucide/icons/refresh-cw.svg?raw';
import tag from 'lucide/icons/tag.svg?raw';
import trash from 'lucide/icons/trash-2.svg?raw';
import triangle from 'lucide/icons/triangle-alert.svg?raw';
import x from 'lucide/icons/x.svg?raw';
import { language, languages, readableError, selectLanguage, t, type Language, type Message } from './i18n';
import { relativeReleaseTime } from './release-time';
import './style.css';

interface Repo { owner: string; name: string }
interface DirectLink { url: string; name: string }
interface Settings { repos: Repo[]; links: DirectLink[]; directory: string; includeSource: boolean; language?: Language | null }
interface Asset { id: number; name: string; size: number | null }
interface Release {
  id: number;
  tag: string;
  name: string;
  publishedAt: string | null;
  updatedAt: string | null;
  url: string;
  assets: Asset[];
}
interface Progress {
  id: number;
  name: string;
  status: 'running' | 'done' | 'skipped' | 'failed';
  received: number;
  total: number | null;
  error: string | null;
}
interface TokenStatus { configured: boolean; remembered: boolean; canRemember: boolean; storageUnavailable: boolean }
interface AvailableUpdate { version: string; releaseUrl: string; canInstall: boolean }
interface UpdateProgress { received: number; total: number | null }
interface AssetSelection { releaseId: number; assetId: number }
interface RepositoryDownload { repo: Repo; selection?: AssetSelection }
interface DownloadResult { directory: string; succeeded: number; failed: number; release: Release }
interface RepositoryState {
  release?: Release;
  loading?: boolean;
  error?: string;
  downloadError?: string;
  progress?: Map<number, Progress>;
  result?: DownloadResult;
  request?: number;
  activeAll?: boolean;
  activeAssets?: Set<number>;
}

const root = document.querySelector<HTMLDivElement>('#app')!;
const modal = document.querySelector<HTMLDialogElement>('#dialog')!;
const states = new Map<string, RepositoryState>();
let settings: Settings = { repos: [], links: [], directory: '', includeSource: false };
let view: 'repos' | 'links' = 'repos';
interface DirectState { progress?: Progress; directory?: string; error?: string; running?: boolean }
const directStates = new Map<string, DirectState>();
let selected: string | undefined;
// Downloads run independently of each other; `running` counts every one in flight.
let running = 0;
const batches: { repos?: { total: number; finished: number }; links?: { total: number; finished: number } } = {};
const repoBusy = (state: RepositoryState) => !!state.activeAll || (state.activeAssets?.size ?? 0) > 0;
const batchLabel = (batch: { total: number; finished: number }) =>
  tr('downloadBatch', { current: Math.min(batch.finished + 1, batch.total), total: batch.total });

async function runPool<T>(items: T[], limit: number, worker: (item: T) => Promise<void>) {
  let next = 0;
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (next < items.length) await worker(items[next++]!);
  }));
}
let batchSummary: { success: number; failed: number } | undefined;
let busy = false;
let initialized = false;
let appVersion: string | undefined;
let checkingUpdate = false;
let configError = '';
let tokenStatus: TokenStatus = { configured: false, remembered: false, canRemember: false, storageUnavailable: false };

const encode: Record<string, string> = {
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
};
const safe = (value: unknown) => String(value ?? '').replace(/[&<>"']/g, (c) => encode[c]!);
const tr = (key: Message, values?: Record<string, string | number>) => safe(t(key, values));
const slug = (repo: Repo) => `${repo.owner}/${repo.name}`;
const key = (repo: Repo) => slug(repo).toLowerCase();
const selectedRepo = () => settings.repos.find((repo) => key(repo) === selected);
const errorMessage = (error: unknown) => error instanceof Error ? error.message : String(error);
function stateFor(repo: Repo): RepositoryState {
  const id = key(repo);
  let state = states.get(id);
  if (!state) { state = {}; states.set(id, state); }
  return state;
}

function bytes(count: number | null | undefined): string {
  if (count == null) return '—';
  const scales = ['B', 'KB', 'MB', 'GB'];
  let value = count;
  let scale = 0;
  while (value >= 1024 && scale < scales.length - 1) { value /= 1024; scale++; }
  return `${new Intl.NumberFormat(language, { maximumFractionDigits: scale === 0 ? 0 : 1 }).format(value)} ${scales[scale]}`;
}

function releaseTimestamp(release: Release): string {
  for (const [key, iso] of [
    ['releaseUpdated', release.updatedAt],
    ['releasePublished', release.publishedAt],
  ] as const) {
    if (!iso) continue;
    const time = new Date(iso);
    if (!Number.isFinite(time.getTime())) continue;
    const exact = new Intl.DateTimeFormat(language, { dateStyle: 'medium', timeStyle: 'short' }).format(time);
    return `<time datetime="${safe(iso)}" data-release-time="${key}" title="${tr(key, { date: exact })}">${tr(key, { date: relativeReleaseTime(time, language) })}</time>`;
  }
  return '';
}

function refreshReleaseTimestamp() {
  const stamp = root.querySelector<HTMLTimeElement>('time[data-release-time]');
  const key = stamp?.dataset.releaseTime;
  if (!stamp || (key !== 'releaseUpdated' && key !== 'releasePublished')) return;

  const label = t(key, { date: relativeReleaseTime(new Date(stamp.dateTime), language) });
  if (stamp.textContent !== label) stamp.textContent = label;
}

function displayLink(link: DirectLink) {
  const url = new URL(link.url);
  const path = url.pathname.split('/').filter(Boolean).at(-1);
  let filename = path ?? url.hostname;
  try { filename = decodeURIComponent(filename); } catch { /* Keep the original path. */ }
  return { host: url.host, title: link.name || filename };
}

function render() {
  const repo = selectedRepo();
  const state = repo ? stateFor(repo) : undefined;
  const release = state?.release;
  const disabled = !initialized || busy;
  const locked = disabled || running > 0;
  root.innerHTML = `
    <div class="shell">
      <aside class="sidebar">
        <div class="brand"><span class="mark">${download}</span><div><strong>FetchDock</strong>${appVersion ? `<span dir="ltr" class="app-version">v${safe(appVersion)}</span>` : ''}</div></div>
        <nav class="sections" aria-label="${tr('downloadType')}">
          <button class="button secondary" data-action="view-repos" aria-pressed="${view === 'repos'}">${github} ${tr('githubRepos')}</button>
          <button class="button secondary" data-action="view-links" aria-pressed="${view === 'links'}">${linkIcon} ${tr('directLinks')}</button>
        </nav>
        ${view === 'repos' ? `
        <div class="repo-heading"><h2>${tr('repositories')}</h2><button class="icon-button" data-action="add" aria-label="${tr('addRepo')}" title="${tr('addRepo')}" ${disabled ? 'disabled' : ''}>${plus}</button></div>
        <nav aria-label="${tr('githubRepos')}" class="repo-list">
          ${settings.repos.map(item => {
            const id = key(item);
            const value = stateFor(item);
            return `<button class="repo ${selected === id ? 'current' : ''}" data-action="select" data-id="${safe(id)}" aria-current="${selected === id ? 'true' : 'false'}">
              <span class="repo-icon">${github}</span><span class="repo-label"><strong>${safe(item.name)}</strong><small>${safe(item.owner)}</small></span>
              ${repoBusy(value) ? `<span class="mini-spin" aria-label="${tr('downloading')}"></span>` : value.result?.failed === 0 ? `<span class="repo-done">${check}</span>` : chevron}
            </button>`;
          }).join('')}
          ${settings.repos.length ? '' : `<p class="repo-empty">${tr('noRepos')}</p>`}
        </nav>

        ` : '<div class="sidebar-gap"></div>'}
        <div class="sidebar-foot">
          ${view === 'repos'
            ? `<button class="button secondary batch" data-action="all" ${!settings.repos.length || disabled || batches.repos ? 'disabled' : ''}>${layers}${batches.repos ? batchLabel(batches.repos) : t('downloadRepos')}</button>`
            : `<button class="button secondary batch" data-action="all-links" ${!settings.links.length || disabled || batches.links ? 'disabled' : ''}>${layers}${batches.links ? batchLabel(batches.links) : t('downloadLinks')}</button>`}
          ${batchSummary ? `<p class="batch-summary" role="status">${tr('result', batchSummary)}</p>` : ''}
        </div>
      </aside>
      <main>
        <header class="topbar">
          <div class="crumb">${view === 'links' ? `${linkIcon}<span>${tr('directLinks')}</span>` : `${github}<span>GitHub</span>${repo ? `${chevron}<span>${safe(slug(repo))}</span>` : ''}`}</div>
          <div class="header-actions">
            <button class="button secondary location" data-action="check-update" ${locked || checkingUpdate ? 'disabled' : ''}>${refresh}<span>${tr('checkUpdate')}</span></button>
            <button class="button secondary location" data-action="choose" ${locked ? 'disabled' : ''}>${folder}<span>${tr('settings')}</span></button>
          </div>
        </header>
        <div class="content">
          ${configError ? `<div class="notice" role="alert">${triangle}<span>${safe(readableError(configError))}</span></div>` : ''}
          ${view === 'links' ? `
            <div class="title-row">
              <div><h1>${tr('directLinks')}</h1><p>${tr('directDescription')}</p></div>
              <button class="button primary" data-action="add-link" ${disabled ? 'disabled' : ''}>${plus}${tr('addLink')}</button>
            </div>
            <div id="direct-list"></div>
          ` : repo && state ? `
            <div class="title-row"><div><h1>${safe(repo.name)}</h1><p>${safe(repo.owner)}</p></div>
              <button class="icon-button" data-action="delete" aria-label="${tr('deleteRepo')}" title="${tr('deleteRepo')}" ${disabled || repoBusy(state) ? 'disabled' : ''}>${trash}</button>
            </div>
            <section class="release-card">
              <span class="release-icon">${tag}</span>
              <div class="release-text">
                <span class="release-label">${tr('latest')}</span>
                <h2>${safe(release?.name ?? (state.loading ? t('checking') : t('noReleaseInfo')))}</h2>
                ${release ? `<p><code>${safe(release.tag)}</code>${releaseTimestamp(release)}</p>` : ''}
              </div>
              <div class="release-actions">
                <button class="icon-button" data-action="refresh" aria-label="${tr('refresh')}" title="${tr('refresh')}" ${disabled || state.loading || repoBusy(state) ? 'disabled' : ''}>${refresh}</button>
                ${release ? `<button class="icon-button" data-action="release" aria-label="${tr('viewRelease')}" title="${tr('viewRelease')}">${arrow}</button>` : ''}
              </div>
            </section>
            ${state.error ? `<div class="notice" role="alert">${triangle}<span>${safe(readableError(state.error))}</span></div>` : ''}
            <section class="assets">
              <div class="section-heading">
                <h2>${tr('assets')} ${release ? `<span class="count">${new Intl.NumberFormat(language).format(release.assets.length)}</span>` : ''}</h2>
                <button class="button primary" data-action="download" ${disabled || state.loading || !release?.assets.length || repoBusy(state) ? 'disabled' : ''}>${download}${state.activeAll ? t('downloading') : t('downloadAssets')}</button>
              </div>
              <div id="asset-list"></div>
            </section>
          ` : `
            <section class="empty">
              <span class="empty-icon">${packageIcon}</span>
              <h1>${tr('addGithub')}</h1>
              <p>${tr('repoDescription')}</p>
              <button class="button primary" data-action="add" ${disabled ? 'disabled' : ''}>${plus}${tr('addRepo')}</button>
            </section>
          `}
        </div>
        <footer><span>${folder}<span class="path" dir="auto" title="${safe(settings.directory)}">${safe(settings.directory || t('noDirectory'))}</span></span>
          <button class="text-button" data-action="open-root" ${!settings.directory ? 'disabled' : ''}>${tr('openFolder')}${arrow}</button>
        </footer>
      </main>
    </div>`;
  renderAssets();
  renderLinks();
}

function renderAssets() {
  const target = root.querySelector('#asset-list');
  const repo = selectedRepo();
  if (!target || !repo) return;
  const state = stateFor(repo);
  const ids = new Map(state.release?.assets.map(asset => [asset.id, asset]) ?? []);
  for (const progress of (repoBusy(state) ? state.progress?.values() : undefined) ?? []) {
    if (!ids.has(progress.id)) ids.set(progress.id, { id: progress.id, name: progress.name, size: progress.total });
  }
  target.innerHTML = `
    ${state.downloadError ? `<div class="notice" role="alert">${triangle}<span>${safe(readableError(state.downloadError))}</span></div>` : ''}
    ${state.result ? `<div class="result" role="status"><span>${state.result.failed ? triangle : check}${tr('result', { success: state.result.succeeded, failed: state.result.failed })}</span><button class="text-button" data-action="open-result">${tr('viewFiles')}${arrow}</button></div>` : ''}
    ${ids.size ? `<ul class="asset-list">${[...ids.values()].map(asset => {
      const progress = state.progress?.get(asset.id);
      const total = progress?.total ?? asset.size;
      const percent = progress?.status === 'running' && total
        ? Math.min(100, Math.round(100 * progress.received / total)) : null;
      const status = progress?.status === 'failed' ? t('failed')
        : progress?.status === 'done' ? t('downloaded')
        : progress?.status === 'skipped' ? t('alreadyExists')
        : progress?.status === 'running' ? bytes(progress.received) : '';
      const action = progress?.status === 'failed' ? tr('retry') : tr('downloadFile');
      const disabled = busy || state.loading || !!state.activeAll || !!state.activeAssets?.has(asset.id);
      return `<li class="asset release-asset"><span class="asset-icon">${packageIcon}</span><div class="asset-name">
        <strong title="${safe(asset.name)}">${safe(asset.name)}</strong>
        ${progress?.error ? `<small class="asset-error">${safe(readableError(progress.error))}</small>` : ''}
        ${progress?.status === 'running' ? `<progress max="100" ${percent == null ? '' : `value="${percent}"`} aria-label="${tr('progress')}"></progress>` : ''}
      </div><span class="asset-size">${bytes(total)}</span><span class="asset-status ${progress?.status ?? ''}">${safe(status)}</span>
        <button class="icon-button" data-action="download-asset" data-id="${asset.id}" ${disabled ? 'disabled' : ''} aria-label="${action}: ${safe(asset.name)}" title="${action}">${download}</button>
      </li>`;
    }).join('')}</ul>` : `<div class="no-assets">${state.loading ? t('loadingAssets') : t('noAssets')}</div>`}`;
}

function renderLinks() {
  const target = root.querySelector('#direct-list');
  if (!target) return;
  if (!settings.links.length) {
    target.innerHTML = `<div class="no-assets">${tr('noLinks')}</div>`;
    return;
  }
  target.innerHTML = `<ul class="asset-list">${settings.links.map((item, index) => {
    const value = directStates.get(item.url);
    const disabled = busy || !!value?.running;
    const progress = value?.progress;
    const { title, host } = displayLink(item);
    const name = progress?.name || title;
    const running = progress?.status === 'running';
    const percent = running && progress.total
      ? Math.min(100, Math.round(progress.received * 100 / progress.total))
      : null;
    const error = value?.error ?? progress?.error;
    return `<li class="asset direct-item">
      <span class="asset-icon">${linkIcon}</span>
      <div class="asset-name"><strong title="${safe(name)}">${safe(name)}</strong>
        <small class="${error ? 'asset-error' : 'link-host'}">${safe(error ? readableError(error) : host)}</small>
        ${running ? `<progress max="100" ${percent == null ? '' : `value="${percent}"`} aria-label="${tr('progress')}"></progress>` : ''}
      </div>
      <span class="asset-status ${error ? 'failed' : progress?.status ?? ''}">${error ? t('failed') : value?.directory ? t('downloaded') : running ? bytes(progress.received) : ''}</span>
      <div class="direct-actions">
        ${value?.directory ? `<button class="icon-button" data-action="open-link-result" data-index="${index}" aria-label="${tr('openFolder')}" title="${tr('openFolder')}">${folder}</button>` : ''}
        <button class="icon-button" data-action="download-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${error ? t('retry') : t('downloadFile')}" title="${error ? t('retry') : t('downloadFile')}">${download}</button>
        <button class="icon-button" data-action="delete-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${tr('removeLink')}" title="${tr('removeLink')}">${trash}</button>
      </div>
    </li>`;
  }).join('')}</ul>`;
}

function addLinkDialog() {
  const dialog = showDialog(t('addLink'), `
    <form>
      <label for="direct-input">${tr('fileUrl')}</label>
      <input type="url" id="direct-input" placeholder="https://example.com/file.zip" required autofocus>
      <label for="direct-name" class="token-label">${tr('filename')} <small>${tr('optional')}</small></label>
      <input type="text" id="direct-name" placeholder="${tr('autoFilename')}">
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions"><button type="button" class="button secondary" data-action="close">${tr('cancel')}</button><button class="button primary">${plus}${tr('add')}</button></div>
    </form>`);
  dialog.querySelector('form')!.addEventListener('submit', async event => {
    event.preventDefault();
    const button = dialog.querySelector<HTMLButtonElement>('button:not([type])')!;
    if (button.disabled) return;
    button.disabled = true;
    const input = dialog.querySelector<HTMLInputElement>('#direct-input')!.value;
    const name = dialog.querySelector<HTMLInputElement>('#direct-name')!.value;
    try {
      const link = await invoke<DirectLink>('parse_link', { input, name });
      if (settings.links.some(item => item.url === link.url)) throw new Error(t('duplicateLink'));
      if (!await save({ ...settings, links: [...settings.links, link] })) throw new Error(configError);
      dialog.close();
      render();
    } catch (error) {
      dialog.querySelector('.form-error')!.textContent = readableError(error);
      button.disabled = false;
    }
  });
}

async function batchLinks(links: DirectLink[]) {
  links = links.filter(link => !directStates.get(link.url)?.running);
  if (!links.length || busy) return;
  const multiple = links.length > 1;
  if (multiple) {
    if (batches.links) return;
    batches.links = { total: links.length, finished: 0 };
    batchSummary = undefined;
  }
  let failures = 0;
  await runPool(links, 3, async link => {
    const value: DirectState = {
      running: true,
      progress: { id: 0, name: displayLink(link).title, status: 'running', received: 0, total: null, error: null },
    };
    directStates.set(link.url, value);
    running++;
    render();
    const onProgress = new Channel<Progress>();
    onProgress.onmessage = progress => {
      value.progress = progress;
      renderLinks();
    };
    try {
      value.directory = await invoke<string>('download_link', {
        link, directory: settings.directory, onProgress,
      });
      value.error = undefined;
    } catch (error) {
      value.error = errorMessage(error);
      value.progress = undefined;
      failures++;
    } finally {
      value.running = false;
      running--;
      if (multiple && batches.links) batches.links.finished++;
      render();
    }
  });
  batches.links = undefined;
  if (multiple) batchSummary = { success: links.length - failures, failed: failures };
  render();
}

async function loadRelease(repo: Repo, force = false) {
  const state = stateFor(repo);
  if (state.loading || (state.release && !force)) return;
  const request = (state.request ?? 0) + 1;
  state.request = request;
  state.loading = true;
  state.error = undefined;
  render();
  try {
    const result = await invoke<Release>('latest_release', { repo, includeSource: settings.includeSource });
    if (state.request === request) {
      if (state.release && state.release.id !== result.id) {
        state.progress = undefined;
        state.result = undefined;
        state.downloadError = undefined;
      }
      state.release = result;
    }
  } catch (error) {
    if (state.request === request) state.error = errorMessage(error);
  } finally {
    if (state.request === request) {
      state.loading = false;
      render();
    }
  }
}

async function save(next: Settings) {
  if (busy) return false;
  busy = true;
  configError = '';
  try {
    await invoke('save_settings', { settings: next });
    settings = next;
    selectLanguage(settings.language);
    return true;
  } catch (error) {
    configError = errorMessage(error);
    return false;
  } finally {
    busy = false;
  }
}

function showDialog(title: string, body: string) {
  const dialog = modal;
  dialog.innerHTML = `<div class="dialog-heading"><h2 id="dialog-title">${safe(title)}</h2><button type="button" class="icon-button" data-action="close" aria-label="${tr('close')}">${x}</button></div>${body}`;
  dialog.showModal();
  return dialog;
}

function addDialog() {
  const dialog = showDialog(t('addRepo'), `
    <form id="add-form">
      <label for="repo-input">${tr('repoUrl')}</label>
      <input id="repo-input" name="repo" type="text" placeholder="https://github.com/owner/repo" required autofocus>
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions"><button type="button" class="button secondary" data-action="close">${tr('cancel')}</button><button class="button primary">${plus}${tr('add')}</button></div>
    </form>`);
  dialog.querySelector<HTMLFormElement>('form')!.addEventListener('submit', async event => {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget as HTMLFormElement;
    const input = form.querySelector<HTMLInputElement>('input')!;
    const errorText = form.querySelector('.form-error')!;
    const button = form.querySelector<HTMLButtonElement>('button[type=submit], button:not([type])')!;
    button.disabled = true;
    try {
      const repo = await invoke<Repo>('parse_repo', { input: input.value });
      if (settings.repos.some(item => key(item) === key(repo))) throw new Error(t('duplicateRepo'));
      if (!await save({ ...settings, repos: [...settings.repos, repo] })) throw new Error(configError);
      selected = key(repo);
      dialog.close();
      render();
      void loadRelease(repo);
    } catch (error) {
      errorText.textContent = readableError(error);
      button.disabled = false;
    }
  });
}

async function checkUpdateDialog() {
  if (checkingUpdate || busy || running > 0) return;
  checkingUpdate = true;
  const dialog = showDialog(t('checkUpdate'), '<div class="update-status" role="status"></div>');
  const content = dialog.querySelector<HTMLDivElement>('.update-status')!;
  content.textContent = t('checking');
  try {
    const update = await invoke<AvailableUpdate | null>('check_app_update');
    if (!dialog.open || !content.isConnected) return;
    if (!update) {
      content.textContent = t('updateCurrent');
      return;
    }
    content.innerHTML = `<p>${tr('updateAvailable', { version: update.version })}</p>
      ${update.canInstall ? '' : `<p class="token-hint">${tr('updateManual')}</p>`}
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions">
        <button class="button primary" id="update-action">${update.canInstall ? download : arrow}
          ${tr(update.canInstall ? 'installUpdate' : 'viewRelease')}
        </button>
      </div>`;
    const action = content.querySelector<HTMLButtonElement>('#update-action')!;
    const message = content.querySelector<HTMLParagraphElement>('.form-error')!;
    action.addEventListener('click', async () => {
      message.textContent = '';
      if (!update.canInstall) {
        await invoke('open_release', { url: update.releaseUrl }).catch(error => {
          message.textContent = readableError(error);
        });
        return;
      }
      action.disabled = true;
      const cancel = (event: Event) => event.preventDefault();
      dialog.addEventListener('cancel', cancel);
      const close = dialog.querySelector<HTMLButtonElement>('[data-action=close]')!;
      close.disabled = true;
      const progress = document.createElement('progress');
      progress.max = 100;
      progress.setAttribute('aria-label', t('progress'));
      content.prepend(progress);
      const onProgress = new Channel<UpdateProgress>();
      onProgress.onmessage = value => {
        if (value.total === 0) {
          progress.value = 100;
          action.textContent = t('updateInstalling');
        } else if (value.total) {
          progress.value = Math.min(100, 100 * value.received / value.total);
        }
      };
      action.textContent = t('downloading');
      try {
        await invoke('install_app_update', { onProgress });
      } catch (error) {
        message.textContent = readableError(error);
        progress.remove();
        action.textContent = t('installUpdate');
        action.disabled = false;
        close.disabled = false;
        dialog.removeEventListener('cancel', cancel);
      }
    });
  } catch (error) {
    content.textContent = readableError(error);
  } finally {
    checkingUpdate = false;
  }
}

function settingsDialog() {
  let nextDirectory = settings.directory;
  const dialog = showDialog(t('settings'), `
    <form id="settings-form">
      <label for="language">${tr('language')}</label>
      <select id="language">
        <option value="">${tr('system')}</option>
        ${Object.entries(languages).map(([code, title]) =>
          `<option value="${code}" lang="${code}" ${settings.language === code ? 'selected' : ''}>${safe(title)}</option>`).join('')}
      </select>
      <label for="download-path">${tr('saveDirectory')}</label>
      <div class="folder-picker"><input id="download-path" readonly value="${safe(settings.directory)}">
        <button class="button secondary" type="button" id="pick-folder">${folder}${tr('choose')}</button></div>
      <label for="github-token" class="token-label">${tr('sessionToken')} <small>${tr('optional')}</small></label>
      <input type="password" id="github-token" autocomplete="off" placeholder="${tokenStatus.configured ? t('tokenReplace') : t('privateToken')}">
      <p class="token-hint">${tr('tokenHint')}</p>
      ${tokenStatus.canRemember ? `<label class="checkbox"><input id="remember-token" type="checkbox" ${tokenStatus.remembered ? 'checked' : ''}>${tr('rememberToken')}</label>` : ''}
      ${tokenStatus.configured || tokenStatus.storageUnavailable ? `<label class="checkbox"><input id="clear-token" type="checkbox">${tr('removeToken')}</label>` : ''}
      ${tokenStatus.storageUnavailable ? `<p class="form-error">${tr('errorTokenStorage')}</p>` : ''}
      <label class="checkbox"><input id="sources" type="checkbox" ${settings.includeSource ? 'checked' : ''}>${tr('includeSource')}</label>
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions"><button type="button" class="button secondary" data-action="close">${tr('cancel')}</button><button class="button primary">${check}${tr('save')}</button></div>
    </form>`);
  const message = dialog.querySelector('.form-error')!;
  dialog.querySelector('#pick-folder')!.addEventListener('click', async () => {
    try {
      const path = await open({ directory: true, multiple: false, title: t('chooseFolder') });
      if (typeof path === 'string') {
        nextDirectory = path;
        dialog.querySelector<HTMLInputElement>('#download-path')!.value = path;
      }
    } catch (error) { message.textContent = readableError(error); }
  });
  dialog.querySelector('form')!.addEventListener('submit', async event => {
    event.preventDefault();
    const submit = dialog.querySelector<HTMLButtonElement>('button:not([type])')!;
    if (submit.disabled) return;
    submit.disabled = true;
    const includeSource = dialog.querySelector<HTMLInputElement>('#sources')!.checked;
    const preference = dialog.querySelector<HTMLSelectElement>('#language')!.value as Language | '';
    const tokenInput = dialog.querySelector<HTMLInputElement>('#github-token')!;
    const token = tokenInput.value.trim();
    const forget = dialog.querySelector<HTMLInputElement>('#clear-token')?.checked ?? false;
    const remember = dialog.querySelector<HTMLInputElement>('#remember-token')?.checked ?? false;
    const changeToken = token.length > 0 || forget || remember !== tokenStatus.remembered;
    const reload = settings.includeSource !== includeSource || token.length > 0 || forget;
    if (!await save({ ...settings, directory: nextDirectory, includeSource, language: preference || null })) {
      message.textContent = readableError(configError);
      submit.disabled = false;
      return;
    }
    if (changeToken) {
      try {
        tokenStatus = await invoke<TokenStatus>('set_session_token', {
          token: token || null, remember: remember && !forget, clear: forget,
        });
        tokenInput.value = '';
      } catch (error) {
        message.textContent = readableError(error);
        submit.disabled = false;
        return;
      }
    }
    if (reload) {
      for (const state of states.values()) {
        state.request = (state.request ?? 0) + 1;
        state.loading = false;
        state.release = undefined;
      }
    }
    dialog.close();
    render();
    const repo = selectedRepo();
    if (reload && repo) void loadRelease(repo, true);
  });
}

async function batch(jobs: RepositoryDownload[]) {
  if (!jobs.length || busy) return;
  const multiple = jobs.length > 1;
  if (multiple) {
    if (batches.repos) return;
    batches.repos = { total: jobs.length, finished: 0 };
    batchSummary = undefined;
  }
  let successes = 0;
  let errors = 0;
  await runPool(jobs, multiple ? 2 : 1, async ({ repo, selection }) => {
    const state = stateFor(repo);
    // A repository, or a single asset, is never downloaded twice at once.
    const taken = selection
      ? state.activeAll || state.activeAssets?.has(selection.assetId)
      : repoBusy(state);
    let started = false;
    try {
      if (taken) return;
      state.result = undefined;
      state.downloadError = undefined;
      if (selection) {
        const asset = state.release?.assets.find(item => item.id === selection.assetId);
        if (!asset) return;
        state.progress ??= new Map();
        state.progress.set(asset.id, {
          id: asset.id, name: asset.name, status: 'running', received: 0, total: asset.size, error: null,
        });
        (state.activeAssets ??= new Set()).add(asset.id);
      } else {
        state.progress = new Map();
        state.activeAll = true;
      }
      started = true;
      running++;
      render();
      const onProgress = new Channel<Progress>();
      onProgress.onmessage = progress => {
        state.progress?.set(progress.id, progress);
        if (selected === key(repo)) renderAssets();
      };
      try {
        state.result = await invoke<DownloadResult>('download_release', {
          repo, directory: settings.directory, includeSource: settings.includeSource, onProgress, selection,
        });
        state.release = state.result.release;
        if (state.result.failed) errors++; else successes++;
      } catch (error) {
        state.downloadError = errorMessage(error);
        if (selection) state.progress?.delete(selection.assetId);
        errors++;
      }
    } finally {
      if (started) {
        running--;
        if (selection) state.activeAssets?.delete(selection.assetId); else state.activeAll = false;
      }
      if (multiple && batches.repos) batches.repos.finished++;
      render();
    }
  });
  batches.repos = undefined;
  if (multiple) batchSummary = { success: successes, failed: errors };
  render();
}

async function openPath(path: string) {
  configError = '';
  try {
    await invoke('open_directory', { directory: path });
  } catch (error) {
    configError = errorMessage(error);
  }
  render();
}

document.addEventListener('click', async event => {
  const action = (event.target as Element).closest<HTMLButtonElement>('button[data-action]');
  if (!action || action.disabled) return;
  const repo = selectedRepo();
  switch (action.dataset.action) {
    case 'view-repos': {
      view = 'repos';
      render();
      if (repo) void loadRelease(repo);
      break;
    }
    case 'view-links': view = 'links'; render(); break;
    case 'add-link': addLinkDialog(); break;
    case 'all-links': void batchLinks([...settings.links]); break;
    case 'download-link':
    case 'open-link-result':
    case 'delete-link': {
      const link = settings.links[Number(action.dataset.index)];
      if (!link) break;
      if (action.dataset.action === 'download-link') {
        void batchLinks([link]);
      } else if (action.dataset.action === 'open-link-result') {
        const path = directStates.get(link.url)?.directory;
        if (path) void openPath(path);
      } else {
        if (await save({ ...settings, links: settings.links.filter(item => item.url !== link.url) })) {
          directStates.delete(link.url);
        }
        render();
      }
      break;
    }
    case 'add': addDialog(); break;
    case 'choose': settingsDialog(); break;
    case 'check-update': void checkUpdateDialog(); break;
    case 'close': modal.close(); break;
    case 'select': {
      selected = action.dataset.id;
      const next = selectedRepo();
      render();
      if (next) void loadRelease(next);
      break;
    }
    case 'delete': {
      if (!repo) break;
      const dialog = showDialog(t('deleteRepo'), `<p>${tr('confirmRepo', { repo: slug(repo) })}</p>
        <div class="dialog-actions"><button class="button secondary" data-action="close">${tr('cancel')}</button><button class="button destructive" id="confirm-delete">${tr('remove')}</button></div>`);
      dialog.querySelector('#confirm-delete')!.addEventListener('click', async () => {
        const repos = settings.repos.filter(item => key(item) !== key(repo));
        if (await save({ ...settings, repos })) {
          states.delete(key(repo));
          selected = repos[0] ? key(repos[0]) : undefined;
        }
        dialog.close();
        render();
        const next = selectedRepo();
        if (next) void loadRelease(next);
      });
      break;
    }
    case 'refresh': if (repo) void loadRelease(repo, true); break;
    case 'release': {
      const url = repo && stateFor(repo).release?.url;
      if (url) await invoke('open_release', { url }).catch(error => {
        configError = errorMessage(error);
        render();
      });
      break;
    }
    case 'download': if (repo) void batch([{ repo }]); break;
    case 'download-asset': {
      if (!repo) break;
      const release = stateFor(repo).release;
      const asset = release?.assets.find(item => item.id === Number(action.dataset.id));
      if (release && asset) {
        void batch([{ repo, selection: { releaseId: release.id, assetId: asset.id } }]);
      }
      break;
    }
    case 'all': void batch(settings.repos.map(repo => ({ repo }))); break;
    case 'open-root': void openPath(settings.directory); break;
    case 'open-result': {
      const path = repo && stateFor(repo).result?.directory;
      if (path) void openPath(path);
      break;
    }
  }
});

selectLanguage(null);
render();
window.setInterval(refreshReleaseTimestamp, 60_000);
void getVersion().then(version => {
  appVersion = version;
  render();
}).catch(() => {});
Promise.all([
  invoke<Settings>('load_settings'),
  invoke<TokenStatus>('load_token_status').catch(() => ({ ...tokenStatus, storageUnavailable: true })),
])
  .then(([value, restoredToken]) => {
    settings = value;
    tokenStatus = restoredToken;
    selectLanguage(settings.language);
    selected = value.repos[0] ? key(value.repos[0]) : undefined;
    if (!selected && value.links.length) view = 'links';
    initialized = true;
    render();
    const repo = selectedRepo();
    if (repo) return loadRelease(repo);
  })
  .catch(error => { configError = errorMessage(error); render(); });
