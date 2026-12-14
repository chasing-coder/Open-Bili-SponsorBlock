import '../assets/ui.js';

const root = new URL(location.href);
root.pathname = root.pathname.replace(/\/+$/, '') + '/';
root.search = root.hash = '';
const get = (id) => document.getElementById(id);

for (const provider of ['github', 'google']) {
  const loginUrl = new URL('login/' + provider, root).href;
  get(provider).href = loginUrl;
  get('switch-' + provider).href = loginUrl;
}

async function api(path, body) {
  const options = body === undefined ? {} : {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body)
  };
  const response = await fetch(new URL(path, root), options);
  if (!response.ok) throw new Error('操作失败（HTTP ' + response.status + '）');
  return response.status === 204 ? null : response.json();
}

function tokenView(issued) {
  get('token').value = issued.token;
  get('server').value = issued.server_url;
  get('new-secret').hidden = false;
  get('new-secret').scrollIntoView({block: 'center'});
}

function renderQuota({used, limit, enabled}) {
  get('ai-quota-used').textContent = `${used} / ${limit} 次`;
  get('ai-quota-remaining').textContent = enabled
    ? `剩余 ${Math.max(0, limit - used)} 次`
    : '当前策略未开放 AI 分析';
  const progress = get('ai-quota-progress');
  progress.hidden = limit === 0;
  progress.max = Math.max(1, limit);
  progress.value = Math.min(used, limit);
}

let displayedAccountId;
async function refresh() {
  renderSession(await api('session'));
}

function renderSession(state) {
  if (displayedAccountId !== state.account?.id) {
    get('new-secret').hidden = true;
    get('token').value = get('server').value = '';
  }
  displayedAccountId = state.account?.id;
  get('login').hidden = !!state.account;
  for (const provider of ['github', 'google']) {
    get(provider).hidden = get('switch-' + provider).hidden = !state[provider];
  }
  get('guest-text').textContent = (state.github || state.google
    ? '首次登录自动创建账号。'
    : '服务暂未启用网页登录。') + '访客可直接查询已有片段。';
  for (const id of ['account', 'manage', 'existing']) get(id).hidden = !state.account;
  if (!state.account) return;
  get('create').elements.ai.disabled = state.inference_enabled === false;
  get('create').elements.ai.closest('label').hidden = state.inference_enabled === false;
  document.querySelector('.ai-quota').hidden = state.inference_enabled === false;
  get('name').textContent = state.account.name;
  get('account-id').textContent = '账号 ID · ' + state.account.id;
  renderQuota(state.account.ai_quota);
  get('profile').elements.name.value = state.account.name;
  const queueUserId = get('queue-user-id');
  if (!queueUserId.disabled) queueUserId.checked = state.account.show_queue_user_id;
  const items = state.account.credentials.map(credential => {
    const item = document.createElement('li');
    const name = document.createElement('span');
    const scopes = [credential.allow_ai && 'AI', credential.allow_write && '提交'].filter(Boolean);
    name.textContent = credential.label + (credential.revoked ? '（已撤销）' : ' · ' + (scopes.join(' / ') || '只读'));
    item.append(name);
    if (!credential.revoked) {
      for (const [operation, label] of [['rotate', '轮换'], ['revoke', '撤销']]) {
        const button = document.createElement('button');
        button.textContent = label;
        button.onclick = () => perform(button, async () => {
          if (!confirm(`${label}后旧 Token 将立即失效。继续吗？`)) return;
          const result = await api(`credentials/${credential.id}/${operation}`, {});
          if (result) tokenView(result);
          await refresh();
        });
        item.append(button);
      }
    }
    return item;
  });
  if (!items.length) {
    const item = document.createElement('li');
    item.textContent = '尚未创建凭证';
    items.push(item);
  }
  get('credentials').replaceChildren(...items);
}

async function perform(button, fn) {
  get('message').textContent = '';
  if (button) button.disabled = true;
  try { await fn(); }
  catch (error) { get('message').textContent = error.message; }
  finally { if (button) button.disabled = false; }
}

get('refresh-quota').onclick = () => perform(get('refresh-quota'), async () => {
  const accountId = displayedAccountId;
  const state = await api('session');
  if (displayedAccountId !== accountId) return;
  if (state.account && state.account.id === accountId) {
    renderQuota(state.account.ai_quota);
  } else {
    get('new-secret').hidden = true;
    get('token').value = get('server').value = '';
    renderSession(state);
  }
});

get('create').onsubmit = event => {
  event.preventDefault();
  const values = new FormData(event.currentTarget);
  perform(event.submitter, async () => {
    tokenView(await api('credentials', { label: values.get('label'), allow_ai: values.has('ai'), allow_write: values.has('write') }));
    get('create').reset();
    await refresh();
  });
};
get('profile').onsubmit = event => {
  event.preventDefault();
  const name = new FormData(event.currentTarget).get('name').trim();
  if (!name || Array.from(name).length > 80) {
    get('message').textContent = '昵称应为 1 到 80 个字符。';
    return;
  }
  perform(event.submitter, async () => {
    await api('profile', { name });
    await refresh();
    get('message').textContent = '昵称已保存。';
  });
};
get('logout').onclick = () => perform(get('logout'), async () => {
  await api('logout', {});
  get('new-secret').hidden = true;
  get('token').value = get('server').value = '';
  await refresh();
});
get('queue-user-id').onchange = event => {
  const checkbox = event.currentTarget;
  const show = checkbox.checked;
  perform(checkbox, async () => {
    try {
      await api('queue-privacy', { show_queue_user_id: show });
      get('message').textContent = show ? '队列将显示你的昵称和账号 ID。' : '队列将你的身份显示为「侠名」。';
    } catch (error) {
      checkbox.checked = !show;
      throw error;
    }
  });
};
perform(null, async () => {
  await refresh();
  const login = new URL(location.href).searchParams.get('login');
  if (login === 'denied') get('message').textContent = '未完成授权，可以重新选择账号登录。';
  if (login === 'provider') get('message').textContent = '登录提供方未能完成认证，请稍后重试。';
});

for (const button of document.querySelectorAll('[data-copy]')) {
  button.onclick = async () => {
    const field = get(button.dataset.copy);
    try {
      await navigator.clipboard.writeText(field.value);
      button.lastChild.textContent = '已复制';
      setTimeout(() => { button.lastChild.textContent = '复制'; }, 1800);
    } catch {
      field.select();
      button.lastChild.textContent = '请手动复制';
    }
  };
}
