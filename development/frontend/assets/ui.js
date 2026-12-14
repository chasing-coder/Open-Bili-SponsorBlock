const paths = {
  info:'M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0M12 11v5m0-9v.2',
  home:'M3 10 12 3l9 7v11h-6v-7H9v7H3z',
  user:'M16 8a4 4 0 1 1-8 0 4 4 0 0 1 8 0M4 21v-1a6 6 0 0 1 6-6h4a6 6 0 0 1 6 6v1',
  queue:'M3 6h18M3 12h10M3 18h8M17 11l5 4-5 4z',
  moon:'M20.7 14A9 9 0 0 1 10 3.3 9 9 0 1 0 20.7 14Z',
  sun:'M17 12a5 5 0 1 1-10 0 5 5 0 0 1 10 0M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5',
  key:'M14 14a6 6 0 1 0-4-4l-8 8v4h4v-3h3v-3h3zM16.5 7.5h.01',
  spark:'M10 4Q9 12 2 13q7 1 8 9 1-8 8-9-7-1-8-9ZM19 2v6m-3-3h6',
  shield:'M12 2 3.5 6v5q0 7 8.5 11 8.5-4 8.5-11V6ZM8 12l3 3 5-6',
  clock:'M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0M12 6v6l4 2',
  timer:'M20 14a8 8 0 1 1-16 0 8 8 0 0 1 16 0M9 2h6M12 10v4M18 8l2-2',
  refresh:'M21 10A9 9 0 0 0 5 6L3 9m0-6v6h6m-6 5a9 9 0 0 0 16 4l2-3m0 6v-6h-6',
  search:'M18 10a8 8 0 1 1-16 0 8 8 0 0 1 16 0M16 16l6 6',
  copy:'M9 9h12v12H9zM15 5V3H3v12h2',
  records:'M3 5h18v14H3zM10 9l5 3-5 3z',
  code:'M7 7l-5 5 5 5m10-10 5 5-5 5M14 4l-4 16',
  arrow:'M4 12h16m-6-6 6 6-6 6',
  pending:'M9 4H5v17h14V4h-4M9 2h6v5H9zM8 14l3 3 5-6',
  plus:'M12 4v16M4 12h16',
  lock:'M5 10h14v11H5zM8 10V7a4 4 0 0 1 8 0v3M12 14v3',
};

export function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
  svg.setAttribute('viewBox','0 0 24 24');
  svg.setAttribute('class','icon');
  svg.setAttribute('aria-hidden','true');
  svg.innerHTML = `<path d="${paths[name]}" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>`;
  return svg;
}

// The illustration is inline so the pages work without external assets.
export function mascot() {
  const art = document.createElementNS('http://www.w3.org/2000/svg','svg');
  art.setAttribute('class','art');
  art.setAttribute('viewBox','0 0 470 330');
  art.setAttribute('aria-hidden','true');
  art.innerHTML = `
    <defs>
      <linearGradient id="shell" x2=".65" y2="1"><stop stop-color="#81f7da"/><stop offset="1" stop-color="#00aeaa"/></linearGradient>
      <linearGradient id="glass" x2=".75" y2="1"><stop stop-color="#29546e"/><stop offset="1" stop-color="#102b46"/></linearGradient>
      <linearGradient id="edge" x2="0" y2="1"><stop stop-color="#1dc6bb"/><stop offset="1" stop-color="#008686"/></linearGradient>
    </defs>
    <g fill="none" stroke="#28baa8" opacity=".28">
      <ellipse cx="239" cy="174" rx="198" ry="101" transform="rotate(-19 239 174)" stroke-dasharray="5 7"/>
      <ellipse cx="236" cy="172" rx="168" ry="117" transform="rotate(22 236 172)"/>
    </g>
    <ellipse cx="241" cy="287" rx="103" ry="12" fill="#009c9a" opacity=".14"/>
    <g transform="rotate(-8 238 155)">
      <path d="M204 105 178 54m74 41 32-47" fill="none" stroke="#188e91" stroke-width="10" stroke-linecap="round"/>
      <circle cx="178" cy="54" r="10" fill="#30d5c0"/><circle cx="284" cy="48" r="10" fill="#ffc560"/>
      <rect x="135" y="90" width="230" height="168" rx="43" fill="url(#edge)"/>
      <rect x="116" y="81" width="232" height="170" rx="43" fill="url(#shell)" stroke="#aaffed" stroke-width="3"/>
      <rect x="134" y="100" width="196" height="117" rx="30" fill="url(#glass)" stroke="#71ecda" stroke-width="5"/>
      <path d="M155 143q0-25 23-25h49" stroke="#5c8798" stroke-width="6" fill="none" opacity=".45" stroke-linecap="round"/>
      <path d="M193 144v16m78-16v16m-52 9q13 18 26 0" stroke="#9affeb" stroke-width="10" stroke-linecap="round" fill="none"/>
      <path d="M168 175h11m106 0h11" stroke="#ff9aab" stroke-width="8" stroke-linecap="round"/>
      <path d="M160 232h143" stroke="#048789" stroke-width="6" stroke-linecap="round"/>
      <path d="M160 232h88" stroke="white" stroke-width="6" stroke-linecap="round"/>
      <circle cx="248" cy="232" r="7" fill="white"/>
    </g>
    <g transform="translate(337 174) rotate(12)">
      <rect width="80" height="63" y="5" rx="19" fill="#4462cc"/>
      <rect width="80" height="63" rx="19" fill="#6d8cfb" stroke="#a3bcff" stroke-width="2"/>
      <path d="M21 19v25l18-12.5zm19 0v25l18-12.5zM60 20v23" stroke="white" stroke-width="4" fill="white" stroke-linejoin="round" stroke-linecap="round"/>
    </g>
    <path d="M88 107q-3 22-22 24 19 2 22 24 3-22 22-24-19-2-22-24M378 52q-2 14-16 16 14 2 16 16 2-14 16-16-14-2-16-16" fill="#ffbd48"/>
    <path d="M90 217v24m-12-12h24m293-118v17m-8-8h16" stroke="#34c6b7" stroke-width="6" stroke-linecap="round"/>
    <circle cx="148" cy="278" r="6" fill="#7699fa"/><circle cx="121" cy="65" r="5" fill="#51d9c3"/>`;
  return art;
}

const page = document.body.dataset.page;
const root = page === 'home' ? './' : '../';
document.body.insertAdjacentHTML('afterbegin', `
<header class="topbar"><div class="wrap">
  <a class="brand" href="${root}" aria-label="OBSB 首页">
    <svg viewBox="0 0 36 36" aria-hidden="true">
      <rect width="36" height="36" rx="11" fill="#00a599"/>
      <path d="M9 11v14l10-7zm10 0v14l10-7z" stroke="white" fill="white" stroke-width="2" stroke-linejoin="round"/>
    </svg><span>OBSB</span>
  </a>
  <nav class="topnav" aria-label="主导航">
    <a href="${root}" data-icon="home" data-page="home">首页</a>
    <a href="${root}account/" data-icon="user" data-page="account">用户中心</a>
    <a href="${root}dashboard/" data-icon="queue" data-page="dashboard">AI 队列</a>
    <a href="${root}about/" data-icon="info" data-page="about">关于</a>
  </nav>
  <button id="theme" type="button"></button>
</div></header>`);
document.body.insertAdjacentHTML('beforeend',`
<footer class="footer wrap"><span>OBSB · Open Bili SponsorBlock</span></footer>`);
document.querySelector('.topnav [data-page="'+page+'"]')?.setAttribute('aria-current','page');
document.querySelectorAll('[data-icon]').forEach(el => el.prepend(icon(el.dataset.icon)));
document.querySelector('[data-art]')?.append(mascot());

const theme = document.getElementById('theme');
function setTheme(dark) {
  document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  theme.title = dark ? '切换到浅色模式' : '切换到深色模式';
  theme.setAttribute('aria-label',theme.title);
  theme.replaceChildren(icon(dark ? 'sun' : 'moon'));
}
let dark = false;
try { dark = localStorage.getItem('obsb-theme') === 'dark'; } catch {}
setTheme(dark);
theme.onclick = () => {
  setTheme(document.documentElement.dataset.theme !== 'dark');
  try { localStorage.setItem('obsb-theme',document.documentElement.dataset.theme); } catch {}
};
