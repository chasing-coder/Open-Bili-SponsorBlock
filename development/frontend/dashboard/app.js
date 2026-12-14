import { mascot } from '../assets/ui.js';

const queueUrl = new URL(window.location.href);
queueUrl.pathname = queueUrl.pathname.replace(/\/+$/, '') + '/queue';
queueUrl.search = '';
queueUrl.hash = '';
const search = document.getElementById('search');
const status = document.getElementById('status');
const refreshButton = document.getElementById('refresh');
const count = document.getElementById('count');
let snapshot;
let timer;
let busy = false;
search.oninput = status.onchange = renderJobs;
refreshButton.onclick = refresh;
const labels = { queued: '排队中', running: '处理中', cooldown: '重试冷却' };
const connection = document.getElementById('connection');
const jobs = document.getElementById('jobs');
const updated = document.getElementById('updated');

function appendCell(row, value, className = '') {
  const cell = row.insertCell();
  cell.textContent = value;
  cell.className = className;
  return cell;
}

function emptyRow(message, illustrated = false) {
  const row = document.createElement('tr');
  const cell = appendCell(row, message, 'empty');
  cell.colSpan = 5;
  if (illustrated) cell.prepend(mascot());
  jobs.replaceChildren(row);
}

function render(data) {
  snapshot = data;
  for (const state of Object.keys(labels)) {
    document.getElementById(state).textContent = state === 'running' && Number.isInteger(snapshot.inference_slots)
      ? `${snapshot.running} / ${snapshot.inference_slots}`
      : snapshot[state];
  }
  renderJobs();
  const now = new Date();
  updated.dateTime = now.toISOString();
  updated.textContent = '更新于 ' + now.toLocaleTimeString('zh-CN', { hour12: false });
}

function renderJobs() {
  if (!snapshot) return;
  const term = search.value.trim().toLowerCase();
  const visible = snapshot.jobs.filter(job =>
    (!status.value || job.state === status.value) &&
    [job.videoID, job.cid, job.displayName, job.userID].some(value =>
      String(value ?? '').toLowerCase().includes(term)));
  count.textContent = visible.length;
  if (snapshot.inference_slots === 0) {
    emptyRow('本站未启用 AI 推理', true);
  } else if (!visible.length) {
    emptyRow(snapshot.jobs.length ? '没有符合条件的任务' : '队列空闲，等待新任务', true);
  } else {
    const rows = visible.map(job => {
      const row = document.createElement('tr');
      const video = document.createElement('a');
      video.textContent = job.videoID;
      video.href = 'https://www.bilibili.com/video/' + encodeURIComponent(job.videoID);
      video.target = '_blank';
      video.rel = 'noopener noreferrer';
      appendCell(row, '', 'identifier').append(video);
      appendCell(row, job.cid, 'identifier');
      const actor = appendCell(row, job.displayName || job.userID, 'actor');
      if (job.displayName) {
        const id = document.createElement('small');
        id.className = 'actor-id identifier';
        id.textContent = 'ID ' + job.userID;
        actor.append(id);
      }
      const badge = document.createElement('span');
      badge.className = 'state ' + job.state;
      badge.textContent = labels[job.state];
      row.insertCell().append(badge);
      appendCell(row, job.state === 'cooldown' ? `${job.seconds} 秒后可重试` : `已用 ${job.seconds} 秒`);
      return row;
    });
    jobs.replaceChildren(...rows);
  }
}

async function refresh() {
  if (busy) return;
  busy = true;
  clearTimeout(timer);
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 8000);
  try {
    const response = await fetch(queueUrl, { signal: controller.signal, cache: 'no-store' });
    if (!response.ok) throw new Error('无法读取队列');
    render(await response.json());
    connection.dataset.status = 'ok';
    connection.textContent = '实时更新';
  } catch {
    connection.dataset.status = 'error';
    connection.textContent = '暂时无法更新';
    if (!snapshot) emptyRow('暂时无法读取队列');
  } finally {
    clearTimeout(timeout);
    busy = false;
    timer = setTimeout(refresh, 3000);
  }
}

refresh();
