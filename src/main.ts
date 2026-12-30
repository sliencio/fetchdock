import { getVersion } from '@tauri-apps/api/app';
import { Channel, invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import arrow from 'lucide/icons/arrow-up-right.svg?raw';
import check from 'lucide/icons/check.svg?raw';
import chevron from 'lucide/icons/chevron-right.svg?raw';
import download from 'lucide/icons/download.svg?raw';
import folder from 'lucide/icons/folder.svg?raw';
import fork from 'lucide/icons/git-fork.svg?raw';
import gitBranch from 'lucide/icons/git-branch.svg?raw';
import github from 'lucide/icons/github.svg?raw';
import gitlab from 'lucide/icons/gitlab.svg?raw';
import home from 'lucide/icons/home.svg?raw';
import linkIcon from 'lucide/icons/link-2.svg?raw';
import layers from 'lucide/icons/layers-3.svg?raw';
import packageIcon from 'lucide/icons/package.svg?raw';
import pauseIcon from 'lucide/icons/pause.svg?raw';
import playIcon from 'lucide/icons/play.svg?raw';
import plus from 'lucide/icons/plus.svg?raw';
import refresh from 'lucide/icons/refresh-cw.svg?raw';
import server from 'lucide/icons/server.svg?raw';
import tag from 'lucide/icons/tag.svg?raw';
import trash from 'lucide/icons/trash-2.svg?raw';
import triangle from 'lucide/icons/triangle-alert.svg?raw';
import x from 'lucide/icons/x.svg?raw';
import { language, languages, readableError, selectLanguage, t, type Language, type Message } from './i18n';
import { relativeReleaseTime } from './release-time';
import './style.css';

type Provider = 'github' | 'gitee' | 'gitlab' | 'gitcode' | 'gitea';
type CloseBehavior = 'quit' | 'minimize';
interface Repo { provider: Provider; host: string; owner: string; name: string }
interface DirectLink { url: string; name: string }
interface Settings { repos: Repo[]; links: DirectLink[]; directory: string; includeSource: boolean; language?: Language | null; closeBehavior: CloseBehavior }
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
type ProgressStatus = 'running' | 'done' | 'skipped' | 'failed' | 'paused' | 'cancelled';
interface Progress {
  id: number;
  name: string;
  status: ProgressStatus;
  received: number;
  total: number | null;
  error: string | null;
}
interface TokenStatus { tokens: Record<Provider, boolean>; remembered: Record<Provider, boolean>; canRemember: boolean; storageUnavailable: boolean }
interface TokenUpdate { provider: Provider; token: string | null; remember: boolean; clear: boolean }
interface AvailableUpdate { version: string; releaseUrl: string; canInstall: boolean }
interface UpdateProgress { received: number; total: number | null }
interface AssetSelection { releaseId: number; assetId: number; inReleaseFolder?: boolean }
interface RepositoryDownload { repo: Repo; selection?: AssetSelection }
interface DownloadResult { directory: string; succeeded: number; failed: number; paused: number; cancelled: number; release: Release }
interface LinkResult { directory: string; status: 'done' | 'paused' | 'cancelled' }
type JobAction = 'pause' | 'resume' | 'cancel';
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
  /** Job id of the whole-release download while it runs. */
  allJob?: string;
  /** Job id per asset while its download runs. */
  jobs?: Map<number, string>;
  /** Assets whose files live in the release subfolder rather than the download root. */
  releaseFolder?: Set<number>;
}

const root = document.querySelector<HTMLDivElement>('#app')!;
const modal = document.querySelector<HTMLDialogElement>('#dialog')!;
const states = new Map<string, RepositoryState>();
let settings: Settings = { repos: [], links: [], directory: '', includeSource: false, closeBehavior: 'quit' };
let view: 'repos' | 'links' = 'repos';
interface DirectState { progress?: Progress; directory?: string; error?: string; running?: boolean; job?: string }
const directStates = new Map<string, DirectState>();
let selected: string | undefined;
// Downloads run independently of each other; `running` counts every one in flight.
let running = 0;
const batches: { repos?: { total: number; finished: number }; links?: { total: number; finished: number } } = {};
const repoBusy = (state: RepositoryState) => !!state.activeAll || (state.activeAssets?.size ?? 0) > 0;
const newJob = () => globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
const controlDownload = (job: string, action: JobAction, assets?: number[]) =>
  invoke('control_download', { job, action, assets }).catch(() => {});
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
const emptyTokens = (): Record<Provider, boolean> => ({ github: false, gitee: false, gitlab: false, gitcode: false, gitea: false });
let tokenStatus: TokenStatus = { tokens: emptyTokens(), remembered: emptyTokens(), canRemember: false, storageUnavailable: false };

let toastHost: HTMLDivElement | undefined;
function toast(message: string, kind: 'success' | 'error' | 'info' = 'success') {
  if (!toastHost) {
    toastHost = document.createElement('div');
    toastHost.className = 'toasts';
    toastHost.setAttribute('role', 'status');
    toastHost.setAttribute('aria-live', 'polite');
    document.body.appendChild(toastHost);
  }
  const item = document.createElement('div');
  item.className = `toast ${kind}`;
  item.innerHTML = `${kind === 'error' ? triangle : kind === 'info' ? pauseIcon : check}<span></span>`;
  item.querySelector('span')!.textContent = message;
  item.title = t('close');
  item.addEventListener('click', () => item.remove());
  toastHost.appendChild(item);
  window.setTimeout(() => {
    item.classList.add('leaving');
    window.setTimeout(() => item.remove(), 200);
  }, 4200);
}

const encode: Record<string, string> = {
  '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
};
const safe = (value: unknown) => String(value ?? '').replace(/[&<>"']/g, (c) => encode[c]!);
const tr = (key: Message, values?: Record<string, string | number>) => safe(t(key, values));
const providers: { id: Provider; name: string; icon: string }[] = [
  { id: 'github', name: 'GitHub', icon: github },
  { id: 'gitee', name: 'Gitee', icon: fork },
  { id: 'gitlab', name: 'GitLab', icon: gitlab },
  { id: 'gitcode', name: 'GitCode', icon: gitBranch },
  { id: 'gitea', name: 'Gitea', icon: server },
];
const providerMeta = (id: Provider) => providers.find((item) => item.id === id) ?? providers[0]!;
const slug = (repo: Repo) => `${repo.owner}/${repo.name}`;
const key = (repo: Repo) => `${repo.provider}:${repo.host}:${slug(repo)}`.toLowerCase();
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
  const provider = repo ? providerMeta(repo.provider) : undefined;
  const disabled = !initialized || busy;
  const locked = disabled || running > 0;
  root.innerHTML = `
    <div class="shell">
      <aside class="sidebar">
        <div class="brand"><span class="mark">${download}</span><div><strong>FetchDock</strong>${appVersion ? `<span dir="ltr" class="app-version">v${safe(appVersion)}</span>` : ''}</div></div>
        <nav class="sections" aria-label="${tr('downloadType')}">
          <button class="button secondary" data-action="view-repos" aria-pressed="${view === 'repos'}">${fork} ${tr('githubRepos')}</button>
          <button class="button secondary" data-action="view-links" aria-pressed="${view === 'links'}">${linkIcon} ${tr('directLinks')}</button>
        </nav>
        ${view === 'repos' ? `
        <div class="repo-heading"><h2>${tr('repositories')}</h2><button class="icon-button" data-action="add" aria-label="${tr('addRepo')}" title="${tr('addRepo')}" ${disabled ? 'disabled' : ''}>${plus}</button></div>
        <nav aria-label="${tr('githubRepos')}" class="repo-list">
          ${settings.repos.map(item => {
            const id = key(item);
            const value = stateFor(item);
            const meta = providerMeta(item.provider);
            return `<button class="repo ${selected === id ? 'current' : ''}" data-action="select" data-id="${safe(id)}" aria-current="${selected === id ? 'true' : 'false'}" title="${safe(`${meta.name} ${slug(item)}`)}">
              <span class="repo-icon">${meta.icon}</span><span class="repo-label"><strong>${safe(item.name)}</strong><small>${safe(item.provider === 'github' ? item.owner : `${item.owner} · ${meta.name}`)}</small></span>
              ${repoBusy(value) ? `<span class="mini-spin" aria-label="${tr('downloading')}"></span>` : chevron}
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
          <div class="crumb">${view === 'links' ? `${linkIcon}<span>${tr('directLinks')}</span>` : `${provider?.icon ?? github}<span>${provider?.name ?? tr('githubRepos')}</span>${repo ? `${chevron}<span>${safe(slug(repo))}</span>` : ''}`}</div>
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
                <button class="icon-button" data-action="repo-home" aria-label="${tr('repoHome')}" title="${tr('repoHome')}">${home}</button>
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

// Live progress only paints numbers into the existing row. Rebuilding the list
// on every tick would replace the buttons between mousedown and mouseup and
// swallow pause/cancel clicks.
function paintProgress(row: Element | null, progress: Progress) {
  if (!row) return;
  const bar = row.querySelector<HTMLProgressElement>('progress');
  if (bar && progress.total) bar.value = Math.min(100, Math.round(100 * progress.received / progress.total));
  const status = row.querySelector('.asset-status');
  if (status) status.textContent = bytes(progress.received);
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
    ${state.result && (state.result.succeeded + state.result.failed > 0 || state.result.paused > 0) ? `<div class="result" role="status"><span>${state.result.failed ? triangle : state.result.paused && !state.result.succeeded ? pauseIcon : check}${state.result.succeeded + state.result.failed > 0 ? tr('result', { success: state.result.succeeded, failed: state.result.failed }) : tr('pausedCount', { count: state.result.paused })}${state.result.succeeded + state.result.failed > 0 && state.result.paused > 0 ? ` · ${tr('pausedCount', { count: state.result.paused })}` : ''}</span><button class="text-button" data-action="open-result">${tr('viewFiles')}${arrow}</button></div>` : ''}
    ${ids.size ? `<ul class="asset-list">${[...ids.values()].map(asset => {
      const progress = state.progress?.get(asset.id);
      const total = progress?.total ?? asset.size;
      const percent = (progress?.status === 'running' || progress?.status === 'paused') && total
        ? Math.min(100, Math.round(100 * progress.received / total)) : null;
      const status = progress?.status === 'failed' ? t('failed')
        : progress?.status === 'done' ? t('downloaded')
        : progress?.status === 'skipped' ? t('alreadyExists')
        : progress?.status === 'paused' ? t('paused')
        : progress?.status === 'cancelled' ? t('cancelled')
        : progress?.status === 'running' ? bytes(progress.received) : '';
      const action = progress?.status === 'failed' ? tr('retry') : tr('downloadFile');
      const active = !!state.activeAll || !!state.activeAssets?.has(asset.id);
      const disabled = busy || state.loading || active;
      const settleDisabled = busy || state.loading || !!state.activeAssets?.has(asset.id);
      const jobId = state.activeAll ? state.allJob : state.jobs?.get(asset.id);
      const label = `${safe(asset.name)}`;
      const buttons = progress?.status === 'running'
        ? `<button class="icon-button" data-action="pause-asset" data-id="${asset.id}" ${jobId ? '' : 'disabled'} aria-label="${tr('pause')}: ${label}" title="${tr('pause')}">${pauseIcon}</button>
           <button class="icon-button" data-action="cancel-asset" data-id="${asset.id}" ${jobId ? '' : 'disabled'} aria-label="${tr('cancelDownload')}: ${label}" title="${tr('cancelDownload')}">${x}</button>`
        : progress?.status === 'paused'
        ? `<button class="icon-button" data-action="download-asset" data-id="${asset.id}" ${settleDisabled ? 'disabled' : ''} aria-label="${tr('resume')}: ${label}" title="${tr('resume')}">${playIcon}</button>
           <button class="icon-button" data-action="discard-asset" data-id="${asset.id}" ${settleDisabled ? 'disabled' : ''} aria-label="${tr('discardDownload')}: ${label}" title="${tr('discardDownload')}">${trash}</button>`
        : `<button class="icon-button" data-action="download-asset" data-id="${asset.id}" ${disabled ? 'disabled' : ''} aria-label="${action}: ${label}" title="${action}">${download}</button>`;
      return `<li class="asset release-asset" data-asset-id="${asset.id}"><span class="asset-icon">${packageIcon}</span><div class="asset-name">
        <strong title="${safe(asset.name)}">${safe(asset.name)}</strong>
        ${progress?.error ? `<small class="asset-error">${safe(readableError(progress.error))}</small>` : ''}
        ${progress?.status === 'running' || progress?.status === 'paused' ? `<progress max="100" ${percent == null ? '' : `value="${percent}"`} aria-label="${tr('progress')}"></progress>` : ''}
      </div><span class="asset-size">${bytes(total)}</span><span class="asset-status ${progress?.status ?? ''}">${safe(status)}</span>
        <div class="row-actions">${buttons}</div>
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
    const paused = progress?.status === 'paused';
    const percent = (running || paused) && progress.total
      ? Math.min(100, Math.round(progress.received * 100 / progress.total))
      : null;
    const error = value?.error ?? progress?.error;
    const linkLabel = `${safe(item.name || title)}`;
    let buttons: string;
    if (running) {
      buttons = `<button class="icon-button" data-action="pause-link" data-index="${index}" ${value?.job ? '' : 'disabled'} aria-label="${tr('pause')}: ${linkLabel}" title="${tr('pause')}">${pauseIcon}</button>
        <button class="icon-button" data-action="cancel-link" data-index="${index}" ${value?.job ? '' : 'disabled'} aria-label="${tr('cancelDownload')}: ${linkLabel}" title="${tr('cancelDownload')}">${x}</button>`;
    } else if (paused) {
      buttons = `<button class="icon-button" data-action="download-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${tr('resume')}: ${linkLabel}" title="${tr('resume')}">${playIcon}</button>
        <button class="icon-button" data-action="discard-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${tr('discardDownload')}: ${linkLabel}" title="${tr('discardDownload')}">${trash}</button>`;
    } else {
      buttons = `<button class="icon-button" data-action="download-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${error ? t('retry') : t('downloadFile')}" title="${error ? t('retry') : t('downloadFile')}">${download}</button>`;
    }
    return `<li class="asset direct-item" data-link-index="${index}">
      <span class="asset-icon">${linkIcon}</span>
      <div class="asset-name"><strong title="${safe(name)}">${safe(name)}</strong>
        <small class="${error ? 'asset-error' : 'link-host'}">${safe(error ? readableError(error) : host)}</small>
        ${running || paused ? `<progress max="100" ${percent == null ? '' : `value="${percent}"`} aria-label="${tr('progress')}"></progress>` : ''}
      </div>
      <span class="asset-status ${error ? 'failed' : progress?.status ?? ''}">${error ? t('failed') : value?.directory ? t('downloaded') : paused ? t('paused') : progress?.status === 'cancelled' ? t('cancelled') : running ? bytes(progress.received) : ''}</span>
      <div class="direct-actions">
        ${value?.directory ? `<button class="icon-button" data-action="open-link-result" data-index="${index}" aria-label="${tr('openFolder')}" title="${tr('openFolder')}">${folder}</button>` : ''}
        ${buttons}
        ${running ? '' : `<button class="icon-button" data-action="delete-link" data-index="${index}" ${disabled ? 'disabled' : ''} aria-label="${tr('removeLink')}" title="${tr('removeLink')}">${trash}</button>`}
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
  let completed = 0;
  await runPool(links, 3, async link => {
    const value: DirectState = directStates.get(link.url) ?? {};
    const job = newJob();
    value.running = true;
    value.job = job;
    value.error = undefined;
    value.directory = undefined;
    const previous = value.progress;
    value.progress = {
      id: 0,
      name: previous?.name || displayLink(link).title,
      status: 'running',
      received: previous?.status === 'paused' ? previous.received : 0,
      total: previous?.status === 'paused' ? previous.total : null,
      error: null,
    };
    directStates.set(link.url, value);
    running++;
    render();
    const onProgress = new Channel<Progress>();
    onProgress.onmessage = progress => {
      const previous = value.progress;
      value.progress = progress;
      const index = settings.links.findIndex(item => item.url === link.url);
      if (progress.status === 'running' && previous?.status === 'running' && index >= 0) {
        paintProgress(root.querySelector(`#direct-list [data-link-index="${index}"]`), progress);
      } else {
        renderLinks();
      }
    };
    try {
      const result = await invoke<LinkResult>('download_link', {
        link, directory: settings.directory, job, onProgress,
      });
      value.error = undefined;
      value.directory = result.directory;
      if (result.status === 'done') {
        completed++;
        toast(`${value.progress?.name || displayLink(link).title} · ${t('downloaded')}`);
      }
      if (result.status === 'cancelled') value.progress = undefined;
    } catch (error) {
      value.error = errorMessage(error);
      value.progress = undefined;
      failures++;
      toast(readableError(error), 'error');
    } finally {
      value.running = false;
      value.job = undefined;
      running--;
      if (multiple && batches.links) batches.links.finished++;
      render();
    }
  });
  batches.links = undefined;
  if (multiple) batchSummary = { success: completed, failed: failures };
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
        state.releaseFolder = undefined;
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
      <label for="repo-provider">${tr('provider')}</label>
      <select id="repo-provider">
        <option value="">${tr('autoDetect')}</option>
        ${providers.map(item => `<option value="${item.id}">${item.name}</option>`).join('')}
      </select>
      <label for="repo-input">${tr('repoUrl')}</label>
      <input id="repo-input" name="repo" type="text" placeholder="https://github.com/owner/repo" required autofocus>
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions"><button type="button" class="button secondary" data-action="close">${tr('cancel')}</button><button class="button primary">${plus}${tr('add')}</button></div>
    </form>`);
  dialog.querySelector<HTMLFormElement>('form')!.addEventListener('submit', async event => {
    event.preventDefault();
    if (busy) return;
    const form = event.currentTarget as HTMLFormElement;
    const input = form.querySelector<HTMLInputElement>('#repo-input')!;
    const provider = (form.querySelector<HTMLSelectElement>('#repo-provider')!.value || null) as Provider | null;
    const errorText = form.querySelector('.form-error')!;
    const button = form.querySelector<HTMLButtonElement>('button[type=submit], button:not([type])')!;
    button.disabled = true;
    try {
      const repo = await invoke<Repo>('parse_repo', { input: input.value, provider });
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
  const tokenFields = providers.map(item => `
    <label for="token-${item.id}" class="token-label">${item.name} ${tr('sessionToken')} <small>${tr('optional')}</small></label>
    <input type="password" id="token-${item.id}" autocomplete="off" placeholder="${tokenStatus.tokens[item.id] ? tr('tokenReplace') : tr('privateToken')}">
    <label class="checkbox" id="clear-label-${item.id}" ${tokenStatus.tokens[item.id] ? '' : 'hidden'}><input id="clear-${item.id}" type="checkbox">${tr('removeToken')}</label>`).join('');
  const dialog = showDialog(t('settings'), `
    <form id="settings-form">
      <label for="language">${tr('language')}</label>
      <select id="language">
        <option value="">${tr('system')}</option>
        ${Object.entries(languages).map(([code, title]) =>
          `<option value="${code}" lang="${code}" ${settings.language === code ? 'selected' : ''}>${safe(title)}</option>`).join('')}
      </select>
      <label for="close-behavior">${tr('closeBehavior')}</label>
      <select id="close-behavior">
        <option value="quit" ${settings.closeBehavior === 'quit' ? 'selected' : ''}>${tr('quitApp')}</option>
        <option value="minimize" ${settings.closeBehavior === 'minimize' ? 'selected' : ''}>${tr('minimizeToTray')}</option>
      </select>
      <label for="download-path">${tr('saveDirectory')}</label>
      <div class="folder-picker"><input id="download-path" readonly value="${safe(settings.directory)}">
        <button class="button secondary" type="button" id="pick-folder">${folder}${tr('choose')}</button></div>
      <h3 class="form-section">${tr('privateRepos')}</h3>
      ${tokenFields}
      <p class="token-hint">${tr('tokenHint')}</p>
      ${tokenStatus.canRemember ? `<label class="checkbox"><input id="remember-token" type="checkbox" ${Object.values(tokenStatus.remembered).some(Boolean) ? 'checked' : ''}>${tr('rememberToken')}</label>` : ''}
      ${tokenStatus.storageUnavailable ? `<p class="form-error">${tr('errorTokenStorage')}</p>` : ''}
      <label class="checkbox"><input id="sources" type="checkbox" ${settings.includeSource ? 'checked' : ''}>${tr('includeSource')}</label>
      <p class="form-error" role="alert"></p>
      <div class="dialog-actions"><button type="button" class="button secondary" data-action="close">${tr('close')}</button></div>
    </form>`);
  const message = dialog.querySelector<HTMLElement>('.form-error')!;
  const report = (error?: unknown) => { message.textContent = error === undefined ? '' : readableError(error); };
  const refreshReleases = () => {
    for (const state of states.values()) {
      state.request = (state.request ?? 0) + 1;
      state.loading = false;
      state.release = undefined;
    }
    render();
    const repo = selectedRepo();
    if (repo) void loadRelease(repo, true);
  };
  // Every change is saved right away; there is no separate Save step.
  const persist = async (patch: Partial<Settings>) => {
    if (!await save({ ...settings, ...patch })) { report(configError); return false; }
    report();
    render();
    return true;
  };
  dialog.querySelector<HTMLSelectElement>('#close-behavior')!.addEventListener('change', event => {
    void persist({ closeBehavior: (event.target as HTMLSelectElement).value as CloseBehavior });
  });
  dialog.querySelector<HTMLSelectElement>('#language')!.addEventListener('change', async event => {
    const preference = (event.target as HTMLSelectElement).value as Language | '';
    if (!await persist({ language: preference || null })) return;
    // Reopen so every label follows the new language.
    dialog.close();
    settingsDialog();
  });
  dialog.querySelector('#pick-folder')!.addEventListener('click', async () => {
    try {
      const path = await open({ directory: true, multiple: false, title: t('chooseFolder') });
      if (typeof path === 'string') {
        dialog.querySelector<HTMLInputElement>('#download-path')!.value = path;
        await persist({ directory: path });
      }
    } catch (error) { report(error); }
  });
  dialog.querySelector<HTMLInputElement>('#sources')!.addEventListener('change', async event => {
    if (await persist({ includeSource: (event.target as HTMLInputElement).checked })) refreshReleases();
  });
  const rememberInput = dialog.querySelector<HTMLInputElement>('#remember-token');
  const remember = () => rememberInput?.checked ?? false;
  const applyTokens = async (updates: TokenUpdate[]) => {
    if (!updates.length) return true;
    try {
      tokenStatus = await invoke<TokenStatus>('set_provider_tokens', { updates });
      report();
      refreshReleases();
      return true;
    } catch (error) {
      report(error);
      return false;
    }
  };
  for (const item of providers) {
    const input = dialog.querySelector<HTMLInputElement>(`#token-${item.id}`)!;
    const clearLabel = dialog.querySelector<HTMLElement>(`#clear-label-${item.id}`)!;
    const clearInput = dialog.querySelector<HTMLInputElement>(`#clear-${item.id}`)!;
    const reset = () => {
      const has = tokenStatus.tokens[item.id];
      input.value = '';
      input.placeholder = has ? t('tokenReplace') : t('privateToken');
      clearLabel.hidden = !has;
      clearInput.checked = false;
    };
    input.addEventListener('change', async () => {
      const token = input.value.trim();
      if (!token) return;
      if (await applyTokens([{ provider: item.id, token, remember: remember(), clear: false }])) reset();
    });
    clearInput.addEventListener('change', async () => {
      if (!clearInput.checked) return;
      if (await applyTokens([{ provider: item.id, token: null, remember: false, clear: true }])) reset();
    });
  }
  rememberInput?.addEventListener('change', () => {
    // Tokens already kept for this session follow the checkbox immediately.
    void applyTokens(providers
      .filter(item => tokenStatus.tokens[item.id])
      .map(item => ({ provider: item.id, token: null, remember: remember(), clear: false })));
  });
  dialog.querySelector('form')!.addEventListener('submit', event => {
    event.preventDefault();
    // Pressing Enter in a token field saves it through the blur handler.
    dialog.querySelector<HTMLInputElement>('input:focus')?.blur();
  });
}

async function batch(jobs: RepositoryDownload[]) {
  if (!jobs.length || busy) return;
  // Paused assets continue where they stopped instead of restarting the whole release.
  jobs = jobs.flatMap(({ repo, selection }) => {
    if (selection) return [{ repo, selection }];
    const state = stateFor(repo);
    const release = state.release;
    const paused = release
      ? [...(state.progress?.values() ?? [])].filter(item => item.status === 'paused' && release.assets.some(asset => asset.id === item.id))
      : [];
    return paused.length
      ? paused.map(item => ({ repo, selection: { releaseId: release!.id, assetId: item.id, inReleaseFolder: !!state.releaseFolder?.has(item.id) } }))
      : [{ repo }];
  });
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
      ? !!state.activeAssets?.has(selection.assetId)
      : repoBusy(state);
    let started = false;
    const job = newJob();
    try {
      if (taken) return;
      state.result = undefined;
      state.downloadError = undefined;
      if (selection) {
        const asset = state.release?.assets.find(item => item.id === selection.assetId);
        if (!asset) return;
        state.progress ??= new Map();
        // A resumed download keeps showing the bytes already on disk while
        // the backend verifies the partial file.
        const previous = state.progress.get(asset.id);
        const received = previous?.status === 'paused' ? previous.received : 0;
        state.progress.set(asset.id, {
          id: asset.id, name: asset.name, status: 'running', received, total: asset.size, error: null,
        });
        (state.activeAssets ??= new Set()).add(asset.id);
        (state.jobs ??= new Map()).set(asset.id, job);
        (state.releaseFolder ??= new Set());
        if (selection.inReleaseFolder) state.releaseFolder.add(asset.id);
        else state.releaseFolder.delete(asset.id);
      } else {
        state.progress = new Map();
        state.releaseFolder = new Set(state.release?.assets.map(asset => asset.id));
        state.activeAll = true;
        state.allJob = job;
      }
      started = true;
      running++;
      render();
      const onProgress = new Channel<Progress>();
      onProgress.onmessage = progress => {
        const previous = state.progress?.get(progress.id);
        state.progress?.set(progress.id, progress);
        if (selected !== key(repo)) return;
        if (progress.status === 'running' && previous?.status === 'running') {
          paintProgress(root.querySelector(`#asset-list [data-asset-id="${progress.id}"]`), progress);
        } else {
          renderAssets();
        }
      };
      try {
        state.result = await invoke<DownloadResult>('download_release', {
          repo, directory: settings.directory, includeSource: settings.includeSource, job, onProgress, selection,
        });
        state.release = state.result.release;
        if (state.result.failed) errors++; else if (state.result.succeeded) successes++;
        const { succeeded, failed, paused } = state.result;
        if (selection) {
          const assetName = state.release.assets.find(item => item.id === selection.assetId)?.name ?? '';
          if (succeeded) toast(`${assetName} · ${t('downloaded')}`);
          else if (failed) {
            const error = state.progress?.get(selection.assetId)?.error;
            toast(error ? readableError(error) : t('failed'), 'error');
          }
        } else if (succeeded + failed > 0) {
          toast(`${t('result', { success: succeeded, failed })}${paused > 0 ? ` · ${t('pausedCount', { count: paused })}` : ''}`, failed ? 'error' : paused ? 'info' : 'success');
        }
      } catch (error) {
        state.downloadError = errorMessage(error);
        if (selection) state.progress?.delete(selection.assetId);
        errors++;
        toast(readableError(error), 'error');
      }
    } finally {
      if (started) {
        running--;
        if (selection) {
          state.activeAssets?.delete(selection.assetId);
          state.jobs?.delete(selection.assetId);
        } else {
          state.activeAll = false;
          state.allJob = undefined;
        }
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
        const paused = directStates.get(link.url)?.progress?.status === 'paused';
        if (await save({ ...settings, links: settings.links.filter(item => item.url !== link.url) })) {
          if (paused) void invoke('discard_partial', { directory: settings.directory, link }).catch(() => {});
          directStates.delete(link.url);
        }
        render();
      }
      break;
    }
    case 'pause-link':
    case 'cancel-link': {
      const link = settings.links[Number(action.dataset.index)];
      const job = link && directStates.get(link.url)?.job;
      if (job) void controlDownload(job, action.dataset.action === 'pause-link' ? 'pause' : 'cancel');
      break;
    }
    case 'discard-link': {
      const link = settings.links[Number(action.dataset.index)];
      const value = link && directStates.get(link.url);
      if (!link || !value) break;
      await invoke('discard_partial', { directory: settings.directory, link }).catch(error => {
        value.error = errorMessage(error);
      });
      value.progress = undefined;
      render();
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
    case 'repo-home': {
      if (!repo) break;
      const url = `https://${repo.host}/${slug(repo)}`;
      await invoke('open_release', { url, host: repo.host }).catch(error => {
        configError = errorMessage(error);
        render();
      });
      break;
    }
    case 'release': {
      const url = repo && stateFor(repo).release?.url;
      if (url) await invoke('open_release', { url, host: repo?.host }).catch(error => {
        configError = errorMessage(error);
        render();
      });
      break;
    }
    case 'download': if (repo) void batch([{ repo }]); break;
    case 'download-asset': {
      if (!repo) break;
      const state = stateFor(repo);
      const release = state.release;
      const asset = release?.assets.find(item => item.id === Number(action.dataset.id));
      if (release && asset) {
        void batch([{ repo, selection: { releaseId: release.id, assetId: asset.id, inReleaseFolder: !!state.releaseFolder?.has(asset.id) } }]);
      }
      break;
    }
    case 'pause-asset':
    case 'cancel-asset': {
      if (!repo) break;
      const state = stateFor(repo);
      const id = Number(action.dataset.id);
      const job = state.activeAll ? state.allJob : state.jobs?.get(id);
      if (job) void controlDownload(job, action.dataset.action === 'pause-asset' ? 'pause' : 'cancel', [id]);
      break;
    }
    case 'discard-asset': {
      if (!repo) break;
      const state = stateFor(repo);
      const id = Number(action.dataset.id);
      const directory = state.result?.directory;
      if (!directory) break;
      await invoke('discard_partial', { directory, repo, assetId: id }).catch(error => {
        state.downloadError = errorMessage(error);
      });
      state.progress?.delete(id);
      if (state.result) state.result = { ...state.result, paused: Math.max(0, state.result.paused - 1) };
      render();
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
