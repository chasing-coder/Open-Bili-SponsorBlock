import '../assets/ui.js';

const $ = id => document.getElementById(id);
const base = new URL(location.href);
base.pathname = base.pathname.replace(/\/?$/, "/");
base.search = "";
base.hash = "";

const tabs = Array.from(document.querySelectorAll("[data-section]"));
let signedIn = false;
let templates = [];
let activeSection = "pending";
let usersAfter = -1;
let usersNext = null;
let userId = null;
let userHistory = [];
let auditCursor = null;
let oauthRevision = null;
const providers = ["github", "google"];
let recordQuery = null;
let recordOffsets = [0];
let nextRecordOffset = null;
let editedRecord = null;

function node(tag, value, className) {
  const element = document.createElement(tag);
  if (value !== undefined) element.textContent = value;
  if (className) element.className = className;
  return element;
}

function notice(message, error = false) {
  const element = $("notice");
  element.textContent = message;
  element.className = error ? "error" : "muted";
  element.hidden = !message;
}

function setSession(session) {
  signedIn = Boolean(session.operator);
  $("workspace").hidden = !signedIn;
  $("sign-in").hidden = signedIn || !session.enabled;
  $("operator").hidden = !signedIn;
  $("operator").textContent = session.operator || "";
  $("logout").hidden = !signedIn;
  if (!signedIn) {
    $("login").reset();
    $("policy-form").reset();
    $("oauth-form").reset();
    $("record-search").reset();
    $("record-form").reset();
    $("record-editor").close();
    resetTrainingFeedback();
    recordQuery = null;
    recordOffsets = [0];
    nextRecordOffset = null;
    editedRecord = null;
    $("save-oauth").disabled = true;
    oauthRevision = null;
    for (const id of ["user-rows", "pending-rows", "audit-rows", "policy-select", "version-select", "record-rows"]) {
      $(id).replaceChildren();
    }
    templates = [];
    syncPolicyRemoval();
  }
}

async function request(path, body) {
  const url = new URL(path, base);
  const response = await fetch(url, body === undefined ? {} : {
    method: "POST",
    headers: {"Content-Type": "application/json"},
    body: JSON.stringify(body)
  });
  if (!response.ok) {
    const message = await response.text();
    if (response.status === 401 && path !== "login") setSession({enabled: true});
    const errors = {
      "invalid administrator name or code": "管理员名或动态码错误，或该动态码已用过。",
      "too many sign-in attempts": "登录次数过多，请稍后重试。",
      "administrator sign-in required": "会话已过期，请重新登录。",
      "administrator requests must be same-origin": "浏览器未提供同源校验信息。请直接打开后台页面，并检查反代是否转发 Sec-Fetch-Site。",
      "administrator request origin is invalid": "后台无法识别页面地址。请检查反代是否转发浏览器的 Origin。",
      "administrator login requires HTTPS or local loopback HTTP": "请使用 HTTPS 或本机回环地址访问后台。",
      "invalid Lua policy": "Lua 策略校验失败，请检查脚本语法和返回的规则。",
      "policy not found": "该策略模板已删除，请重新读取策略列表。",
      "default policy is protected": "默认策略不能删除。",
      "policy is assigned to users": "策略仍有账号使用。请先在用户管理中为这些账号更换策略。",
      "segment has already been reviewed": "该片段已被审核，请刷新列表。",
      "invalid videoID or cid": "请检查 BV 和 CID。",
      "invalid UUID": "请检查片段 UUID。",
      "invalid feedback filter": "请检查反馈筛选条件。",
      "training feedback database is unavailable": "反馈库暂时不可用，请稍后刷新。",
      "enter a BV, CID or UUID": "请输入 BV、CID 或 UUID。",
      "segment not found": "该片段已删除，请重新搜索。",
      "segment already exists": "该分 P 已有相同的人工片段。",
      "invalid segment for category, action or duration": "请检查时间区间、视频时长及动作与分类的搭配。",
      "AI segments use skip and have no visibility or lock flags": "AI 片段的动作为跳过，编辑可保留其 AI 来源。",
      "AI analysis is in progress for this scope": "范围内有待处理的 AI 任务，请在完成后清理。",
      "no records matched this scope": "该范围内没有可删除的记录。",
      "OAuth settings changed; reload the form": "另一处已保存 OAuth 设置，请重新读取表单。",
      "OAuth settings changed on disk; restart the service": "本地配置已被修改，请先重启服务。",
      "OAuth requires a public service URL": "启用 OAuth 登录前，请填写公开服务地址。",
      "public URL must be HTTPS with an optional path prefix, or loopback HTTP": "请填写有效的 HTTPS 公开地址。开发时可使用回环 HTTP。",
      "GitHub OAuth requires a valid Client ID and Client Secret": "请填写有效的 GitHub Client ID 和 Client Secret。",
      "Google OAuth requires a valid Client ID and Client Secret": "请填写有效的 Google Client ID 和 Client Secret。"
    };
    throw new Error(errors[message] || message || "请求失败");
  }
  if (response.status !== 204) return response.json();
}

async function run(work, control) {
  if (control) control.disabled = true;
  notice("");
  try { await work(); }
  catch (error) { notice(error.message, true); }
  finally { if (control) control.disabled = false; }
}

function actionButton(label, work, className) {
  const button = node("button", label, className);
  button.type = "button";
  button.addEventListener("click", () => run(work, button));
  return button;
}

function displayRows(id, rows, empty) {
  $(id).replaceChildren(...(rows.length ? rows : [node("p", empty, "muted")]));
}

function time(seconds) {
  return new Date(seconds * 1000).toLocaleString();
}

async function mutate(action, refresh, message) {
  await request("actions", action);
  await refresh();
  notice(message);
}

async function loadPending() {
  const rows = await request("pending");
  if (!signedIn) return;
  displayRows("pending-rows", rows.map(row => {
    const entry = node("article", undefined, "entry");
    const heading = node("div", undefined, "row split");
    const link = node("a", row.bv);
    link.href = "https://www.bilibili.com/video/" + encodeURIComponent(row.bv);
    link.target = "_blank";
    link.rel = "noopener noreferrer";
    heading.append(link, node("span", row.category, "muted"));
    const actions = node("div", undefined, "row");
    const review = approve => () => mutate({action: "review", uuid: row.uuid, approve}, loadPending, approve ? "片段已通过审核。" : "片段已拒绝。");
    actions.append(actionButton("通过", review(true), "primary"), actionButton("拒绝", review(false), "danger"));
    const submitter = row.user === 0 ? "匿名投稿 · 用户 #0" : "用户 #" + row.user + " · 凭证 #" + row.credential;
    entry.append(heading, node("p", row.start + " – " + row.end + " 秒 · CID " + row.cid),
      node("p", submitter, "muted"),
      node("p", row.uuid, "muted mono"), actions);
    return entry;
  }), "当前没有待审核片段。");
}

function userCard(user) {
  const entry = node("article", undefined, "entry");
  const heading = node("div", undefined, "row split");
  const system = user.id === 0;
  const status = (user.blocked ? "已封禁" : "正常") + " · "
    + (system ? "系统账号" : user.credentials + " 个有效凭证");
  heading.append(node("strong", "#" + user.id + " " + user.name), node("span", status, user.blocked ? "error" : "muted"));
  const current = node("select");
  current.setAttribute("aria-label", "分配策略");
  current.replaceChildren(...templates.map(template => new Option(template.name, template.name, false, template.name === user.policy)));
  const change = (action, message) => mutate({...action, user: user.id}, loadUsers, message);
  const controls = node("div", undefined, "row");
  const blockLabel = user.blocked ? "解封" : "封禁";
  controls.append(current, actionButton("应用策略", () => change({action: "assign_policy", name: current.value}, "已分配策略。")),
    actionButton(blockLabel, () => {
      if (user.blocked || confirm("封禁用户 #" + user.id + "？")) {
        return change({action: "block", blocked: !user.blocked}, "已" + blockLabel + "。");
      }
    }, user.blocked ? "" : "danger"));
  const flags = node("div", undefined, "row");
  for (const flag of user.flags) {
    const button = actionButton(flag.name + " ×", () => change({action: "unflag", flag: flag.name}, "已移除标记。"));
    button.title = flag.expires_at === null ? "永久标记" : "到期 " + time(flag.expires_at);
    button.setAttribute("aria-label", "移除标记 " + flag.name);
    flags.append(button);
  }
  if (!user.flags.length) flags.append(node("span", "无风控或特权标记", "muted"));
  const form = node("form", undefined, "row");
  const name = node("input", undefined, "narrow");
  name.placeholder = "标记名";
  name.setAttribute("aria-label", "标记名");
  name.pattern = "[a-zA-Z0-9_\\-]{1,64}";
  name.required = true;
  const lifetime = node("input", undefined, "narrow");
  lifetime.type = "number";
  lifetime.min = "0";
  lifetime.max = "31536000";
  lifetime.placeholder = "秒数，0 为永久";
  lifetime.setAttribute("aria-label", "有效秒数，0 为永久");
  lifetime.required = true;
  const add = node("button", "添加标记");
  form.append(name, lifetime, add);
  form.addEventListener("submit", event => {
    event.preventDefault();
    run(() => change({action: "flag", flag: name.value, seconds: Number(lifetime.value)}, "已设置标记。"), add);
  });
  entry.append(heading, controls, flags, form);
  return entry;
}

async function loadUsers() {
  const query = userId === null ? "after=" + usersAfter : "id=" + userId;
  const [users, policies] = await Promise.all([request("users?" + query), request("policies")]);
  if (!signedIn || query !== (userId === null ? "after=" + usersAfter : "id=" + userId)) return;
  templates = policies;
  usersNext = users.next;
  $("next-users").disabled = usersNext === null;
  $("prev-users").disabled = !userHistory.length;
  displayRows("user-rows", users.rows.map(userCard), "没有找到用户。");
}

async function loadTemplates(selected = $("policy-select").selectedOptions[0]?.textContent) {
  $("delete-policy").disabled = true;
  templates = await request("policies");
  if (!signedIn) return;
  $("policy-select").replaceChildren(...templates.map(template =>
    new Option(template.name, template.id, false, template.name === selected)));
  await loadVersion();
}

function selectedPolicy() {
  const id = $("policy-select").value;
  return templates.find(template => String(template.id) === id);
}

function syncPolicyRemoval() {
  const policy = selectedPolicy();
  $("delete-policy").disabled = !policy || policy.is_default || policy.assigned_accounts > 0;
  $("policy-usage").textContent = policy
    ? (policy.is_default ? "默认策略 · " : "") + policy.assigned_accounts + " 个账号使用"
    : "";
}

async function loadVersion(version) {
  syncPolicyRemoval();
  const selector = $("policy-select");
  const id = selector.value;
  if (!id) return;
  const policy = await request("policies/" + id + (version ? "?version=" + version : ""));
  if (!signedIn || selector.value !== id) return;
  $("version-select").replaceChildren(...policy.versions.map(number => new Option(
    "v" + number + (number === policy.active_version ? " · 已启用" : ""), number, false, number === policy.version
  )));
  $("activate").disabled = policy.version === policy.active_version;
  const form = $("policy-form");
  form.elements.name.value = selector.selectedOptions[0].textContent;
  form.elements.script.value = policy.script;
}

const auditNames = {
  login: "登录", put_policy: "发布策略", activate_policy: "启用策略版本", assign_policy: "分配策略", delete_policy: "删除策略模板",
  block: "更新封禁", flag: "添加标记", unflag: "移除标记", review: "审核片段",
  save_oauth: "保存 OAuth 设置", create_segment: "新增片段", update_segment: "编辑片段",
  delete_segment: "删除片段", purge_records: "清理片段记录"
};
// Keep each value paired with its column heading in the mobile card layout.
function renderTable(id, rows) {
  const body = $(id);
  const headers = body.closest('table').tHead.rows[0].cells;
  for (const row of rows) {
    for (const cell of row.cells) cell.dataset.label = headers[cell.cellIndex].textContent;
  }
  body.replaceChildren(...rows);
}

async function loadAudit(before) {
  const rows = await request("audit" + (before ? "?before=" + before : ""));
  if (!signedIn) return;
  if (rows.length || !before) {
    renderTable("audit-rows", rows.map(row => {
      const tr = node("tr");
      for (const value of [time(row.created_at), row.operator + " · " + row.channel, auditNames[row.action] || row.action, row.target, row.detail]) {
        tr.append(node("td", value));
      }
      return tr;
    }));
  }
  auditCursor = rows.length === 50 ? rows.at(-1).id : null;
  $("older-audit").disabled = auditCursor === null;
}

function showOAuth(settings) {
  if (!signedIn) return;
  oauthRevision = settings.revision;
  const fields = $("oauth-form").elements;
  fields.public_url.value = settings.public_url || base.origin + base.pathname.slice(0, -"/admindashboard/".length);
  for (const provider of providers) {
    const client = settings[provider];
    fields[provider + "_enabled"].checked = client.enabled;
    fields[provider + "_id"].value = client.client_id;
    fields[provider + "_secret"].value = "";
    fields[provider + "_secret"].placeholder = client.has_secret ? "留空保留已保存的密钥" : "";
  }
  previewCallbacks();
  for (const provider of providers) {
    const callback = settings[provider].callback_url;
    if (callback) $(provider + "-callback").value = callback;
  }
  $("save-oauth").disabled = false;
}

function previewCallbacks() {
  const publicUrl = $("oauth-form").elements.public_url.value.trim().replace(/\/+$/, "");
  for (const provider of providers) {
    $(provider + "-callback").value = publicUrl ? publicUrl + "/account/callback/" + provider : "";
  }
}

async function loadOAuth() {
  $("save-oauth").disabled = true;
  showOAuth(await request("oauth"));
}

const recordCategories = {
  sponsor: ["赞助广告", "skip", "mute", "full"],
  selfpromo: ["自我推广", "skip", "mute", "full"],
  exclusive_access: ["独家访问", "full"],
  interaction: ["互动提醒", "skip", "mute"],
  poi_highlight: ["精彩时刻", "poi"],
  intro: ["片头", "skip", "mute"],
  outro: ["片尾", "skip", "mute"],
  preview: ["预告", "skip", "mute"],
  padding: ["过场", "skip"],
  filler: ["闲聊", "skip", "mute"],
  music_offtopic: ["非音乐部分", "skip"],
  jumpscare: ["惊吓音效", "mute"]
};
const recordActions = {skip: "跳过", mute: "静音", full: "整个视频", poi: "时间点"};

function recordRow(row) {
  const tr = node("tr");
  const video = node("td");
  const link = node("a", row.videoID);
  link.href = "https://www.bilibili.com/video/" + encodeURIComponent(row.videoID);
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  video.append(link, node("small", "CID " + row.cid, "mono record-id muted"));
  const controls = node("td");
  if (row.source === "analysis") {
    const input = row.input_kind === "asr" ? "音频识别" : "字幕";
    controls.append(actionButton("清除 AI 分析", () => purgeRecords(row, true), "danger"));
    tr.append(video, node("td", "AI 分析"), node("td", input), node("td", time(row.analyzed_at)), controls);
    return tr;
  }
  video.append(node("small", row.uuid, "mono record-id muted"));
  const segment = node("td");
  segment.append(node("span", (recordCategories[row.category]?.[0] || row.category) + " · " + (recordActions[row.actionType] || row.actionType)),
    node("small", row.segment.join(" – ") + " 秒", "record-id muted"));
  const flags = [];
  if (row.reviewState === "pending") flags.push("待审");
  if (row.reviewState === "rejected") flags.push("已拒绝");
  if (row.hidden || row.shadowHidden) flags.push("隐藏");
  if (row.locked) flags.push("锁定");
  if (row.source === "human" && row.votes <= -2) flags.push("低票隐藏");
  const state = node("td", flags.join(" · ") || "已入库");
  const actions = node("div", undefined, "row");
  actions.append(actionButton("编辑", () => openRecord(row)), actionButton("删除", () => deleteRecord(row), "danger"));
  controls.append(actions);
  const source = row.source === "ai" ? "AI 片段" : row.legacy ? "社区／旧记录" : row.userId === 0 ? "匿名投稿" : "人工";
  const owner = node("td", source);
  if (row.userId != null) owner.append(node("small", "用户 #" + row.userId, "record-id muted"));
  tr.append(video, owner, segment, state, controls);
  return tr;
}

async function loadRecords() {
  const query = recordQuery;
  const offset = recordOffsets.at(-1);
  const page = query
    ? await request("records?" + new URLSearchParams({...query, offset}))
    : {rows: [], next_offset: null};
  if (!signedIn || recordQuery !== query || recordOffsets.at(-1) !== offset) return;
  if (!page.rows.length && recordOffsets.length > 1) {
    recordOffsets.pop();
    return loadRecords();
  }
  nextRecordOffset = page.next_offset;
  renderTable("record-rows", page.rows.map(recordRow));
  $("record-table").hidden = !page.rows.length;
  $("record-empty").hidden = Boolean(page.rows.length);
  $("record-empty").textContent = query ? "没有匹配的记录。" : "填入 BV、CID 或 UUID 搜索。";
  $("prev-records").disabled = recordOffsets.length === 1;
  $("next-records").disabled = nextRecordOffset === null;
  const purge = $("purge-records");
  purge.hidden = !(page.rows.length && query?.videoID && !query.uuid);
  purge.textContent = query?.cid ? "清理该分 P 全部记录" : "清理该 BV 全部记录";
}

function changeRecordAction() {
  const fields = $("record-form").elements;
  const action = fields.action_type.value;
  const category = fields.category.value;
  const choices = Object.entries(recordCategories).filter(([, item]) => item.slice(1).includes(action));
  fields.category.replaceChildren(...choices.map(([name, item]) => new Option(item[0], name, false, name === category)));
  fields.start.readOnly = action === "full";
  fields.end.readOnly = action === "full" || action === "poi";
  if (action === "full") fields.start.value = fields.end.value = "0";
  if (action === "poi") fields.end.value = fields.start.value;
}

function openRecord(row) {
  editedRecord = row || null;
  const form = $("record-form");
  form.reset();
  const fields = form.elements;
  const ai = row?.source === "ai";
  const underReview = row?.reviewState === "pending" || row?.reviewState === "rejected";
  fields.videoID.value = row?.videoID || recordQuery?.videoID || "";
  fields.cid.value = row?.cid || recordQuery?.cid || "";
  fields.videoID.readOnly = fields.cid.readOnly = Boolean(row);
  fields.action_type.value = row?.actionType || "skip";
  fields.action_type.disabled = ai;
  fields.start.value = row ? row.segment[0] : "";
  fields.end.value = row ? row.segment[1] : "";
  fields.video_duration.value = row?.videoDuration || "";
  fields.hidden.checked = Boolean(row?.hidden);
  fields.hidden.disabled = ai || underReview;
  fields.locked.checked = Boolean(row?.locked);
  fields.locked.disabled = ai;
  $("record-flags").hidden = ai;
  changeRecordAction();
  fields.category.value = row?.category || "sponsor";
  $("record-editor-heading").textContent = row ? (ai ? "编辑 AI 片段" : "编辑人工片段") : "新增人工片段";
  $("record-editor-error").hidden = true;
  $("record-editor").showModal();
}

async function deleteRecord(row) {
  if (!confirm("删除 " + row.videoID + " / " + row.cid + " 的片段 " + row.uuid + "？")) return;
  await request("records", {action: "delete", source: row.source, uuid: row.uuid});
  await loadRecords();
  notice("片段已删除。");
}

async function purgeRecords(scope, aiOnly) {
  const target = scope.videoID + (scope.cid ? " / " + scope.cid : " 的所有分 P");
  const type = aiOnly ? "的 AI 分析和 AI 片段" : "的人工片段、AI 片段和分析记录";
  if (!confirm("删除 " + target + type + "？")) return;
  const result = await request("records", {
    action: "purge", videoID: scope.videoID, cid: scope.cid || null, ai_only: aiOnly
  });
  await loadRecords();
  notice("已清理 " + result.target + "，删除 " + result.detail + "。");
}

let trainingFilters = [];
let trainingCursors = [null];
let trainingNext = null;
let trainingRequest = 0;

function resetTrainingFeedback() {
  trainingRequest++;
  trainingFilters = [];
  trainingCursors = [null];
  trainingNext = null;
  $("training-feedback-search").reset();
  $("training-feedback-rows").replaceChildren();
  $("training-feedback-table").hidden = true;
  $("training-feedback-empty").hidden = true;
  $("training-feedback-prev").disabled = $("training-feedback-next").disabled = true;
}

function trainingFeedbackRow(row) {
  const line = node("tr");
  const cell = (title) => {
    const td = node("td");
    td.append(node("span", title));
    line.append(td);
    return td;
  };
  const labels = {downvote: "AI 点踩", override: "人工覆盖"};
  const stages = {applied: "已生效", quarantined: "风控隔离"};
  const feedback = cell(labels[row.kind] || row.kind);
  feedback.append(node("small", `${time(row.occurred_at)} · ${stages[row.status] || row.status}`, "record-id muted"));
  const video = node("td");
  const link = node("a", row.video_id, "mono");
  link.href = "https://www.bilibili.com/video/" + encodeURIComponent(row.video_id);
  link.target = "_blank";
  link.rel = "noopener noreferrer";
  video.append(link, node("small", `CID ${row.cid}`, "record-id mono muted"));
  const input = {asr: "ASR", subtitle: "字幕"}[row.analysis.input_kind] || row.analysis.input_kind;
  video.append(node("small", `AI ${input} · ${time(row.analysis.analyzed_at)}`, "record-id muted"));
  line.append(video);
  const actor = cell(row.actor.name || `用户 #${row.actor.user_id}`);
  if (row.actor.user_id != null) {
    actor.append(node("small", `账号 #${row.actor.user_id} · 凭证 #${row.actor.credential_id}`, "record-id muted"));
  } else {
    actor.append(node("small", "管理员", "record-id muted"));
  }
  if (row.approved_by) actor.append(node("small", `审核人 ${row.approved_by}`, "record-id muted"));
  const segments = node("td");
  const details = node("details");
  details.append(node("summary", `AI ${row.ai_segments.length} 条 · 人工 ${row.human_segments.length} 条`));
  for (const [label, entries] of [["AI", row.ai_segments], ["人工", row.human_segments]]) {
    for (const item of entries) {
      const category = recordCategories[item.category]?.[0] || item.category;
      const action = recordActions[item.action_type] || item.action_type;
      details.append(node("div", `${label} · ${item.start}–${item.end} 秒 · ${category} · ${action}`, "record-id"),
        node("small", item.uuid, "mono muted"));
    }
  }
  segments.append(details);
  line.append(segments);
  return line;
}

async function loadTrainingFeedback() {
  const generation = ++trainingRequest;
  const before = trainingCursors.at(-1);
  const params = new URLSearchParams(trainingFilters);
  if (before !== null) params.set("before", before);
  $("training-feedback-prev").disabled = $("training-feedback-next").disabled = true;
  const page = await request("training-feedback?" + params);
  if (!signedIn || generation !== trainingRequest) return;
  renderTable("training-feedback-rows", page.rows.map(trainingFeedbackRow));
  $("training-feedback-table").hidden = page.rows.length === 0;
  $("training-feedback-empty").hidden = page.rows.length !== 0;
  trainingNext = page.next;
  $("training-feedback-prev").disabled = trainingCursors.length === 1;
  $("training-feedback-next").disabled = trainingNext === null;
}

$("training-feedback-search").addEventListener("submit", event => {
  event.preventDefault();
  trainingFilters = Array.from(new FormData(event.currentTarget), ([key, value]) => [key, value.trim()])
    .filter(([, value]) => value);
  trainingCursors = [null];
  run(loadTrainingFeedback, event.submitter);
});
$("training-feedback-prev").addEventListener("click", () => {
  trainingCursors.pop();
  run(loadTrainingFeedback);
});
$("training-feedback-next").addEventListener("click", () => {
  trainingCursors.push(trainingNext);
  run(loadTrainingFeedback);
});

const load = {pending: loadPending, records: loadRecords, "training-feedback": loadTrainingFeedback, users: loadUsers, policies: loadTemplates, oauth: loadOAuth, audit: loadAudit};
function showSection(section) {
  activeSection = section;
  for (const tab of tabs) {
    const current = tab.dataset.section === section;
    if (current) tab.setAttribute("aria-current", "page");
    else tab.removeAttribute("aria-current");
    $(tab.dataset.section).hidden = !current;
  }
  return load[section]();
}

async function initialize() {
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
  if (!window.isSecureContext || !(location.protocol === "https:" || location.protocol === "http:" && local)) {
    setSession({enabled: false});
    notice("请使用 HTTPS 或本机回环地址访问后台。", true);
    return;
  }
  const session = await request("session");
  setSession(session);
  if (signedIn) await showSection(activeSection);
  if (!session.enabled) notice("后台未启用。请运行 obsb.exe admin setup 管理员名。");
}

for (const tab of tabs) tab.addEventListener("click", () => run(() => showSection(tab.dataset.section)));
$("login").addEventListener("submit", event => {
  event.preventDefault();
  const form = event.currentTarget;
  const data = new FormData(form);
  run(async () => {
    try { await request("login", Object.fromEntries(data)); }
    finally { form.elements.code.value = ""; }
    await initialize();
  }, event.submitter);
});
$("logout").addEventListener("click", () => run(async () => {
  await request("logout", {});
  setSession({enabled: true});
}, $("logout")));
$("refresh-pending").addEventListener("click", () => run(loadPending, $("refresh-pending")));
$("record-search").addEventListener("submit", event => {
  event.preventDefault();
  const filters = Array.from(new FormData(event.currentTarget), ([key, value]) => [key, value.trim()])
    .filter(([, value]) => value);
  recordQuery = filters.length ? Object.fromEntries(filters) : null;
  recordOffsets = [0];
  nextRecordOffset = null;
  $("purge-records").hidden = true;
  run(loadRecords, event.submitter);
});
$("prev-records").addEventListener("click", () => {
  if (recordOffsets.length === 1) return;
  recordOffsets.pop();
  run(loadRecords);
});
$("next-records").addEventListener("click", () => {
  if (nextRecordOffset === null) return;
  recordOffsets.push(nextRecordOffset);
  nextRecordOffset = null;
  $("next-records").disabled = true;
  run(loadRecords);
});
$("purge-records").addEventListener("click", () => run(() => purgeRecords(recordQuery, false)));
$("new-record").addEventListener("click", () => openRecord());
$("cancel-record").addEventListener("click", () => $("record-editor").close());
$("record-form").elements.action_type.addEventListener("change", changeRecordAction);
$("record-form").elements.start.addEventListener("input", () => {
  const fields = $("record-form").elements;
  if (fields.action_type.value === "poi") fields.end.value = fields.start.value;
});
$("record-form").addEventListener("submit", async event => {
  event.preventDefault();
  const form = event.currentTarget;
  const edit = editedRecord;
  const fields = form.elements;
  const part = {videoID: fields.videoID.value.trim(), cid: fields.cid.value.trim()};
  const action = edit ? {action: "update", uuid: edit.uuid, source: edit.source} : {action: "create", ...part};
  const button = event.submitter;
  const error = $("record-editor-error");
  button.disabled = true;
  error.hidden = true;
  try {
    await request("records", {
      ...action, segment: [Number(fields.start.value), Number(fields.end.value)],
      videoDuration: Number(fields.video_duration.value), category: fields.category.value,
      actionType: fields.action_type.value, hidden: fields.hidden.checked, locked: fields.locked.checked
    });
    $("record-editor").close();
    if (!edit) {
      $("record-search").elements.videoID.value = part.videoID;
      $("record-search").elements.cid.value = part.cid;
      $("record-search").elements.uuid.value = "";
      recordQuery = part;
      recordOffsets = [0];
    }
    await loadRecords();
    notice(edit ? "片段已更新。" : "人工片段已添加。");
  } catch (failure) {
    if ($("record-editor").open) {
      error.textContent = failure.message;
      error.hidden = false;
    } else {
      notice(failure.message, true);
    }
  } finally {
    button.disabled = false;
  }
});
$("find-user").addEventListener("submit", event => {
  event.preventDefault();
  userId = Number(event.currentTarget.elements.id.value);
  userHistory = [];
  run(loadUsers);
});
$("all-users").addEventListener("click", () => {
  $("find-user").reset();
  userId = null;
  usersAfter = -1;
  userHistory = [];
  run(loadUsers);
});
$("prev-users").addEventListener("click", () => {
  usersAfter = userHistory.pop();
  run(loadUsers);
});
$("next-users").addEventListener("click", () => {
  userHistory.push(usersAfter);
  usersAfter = usersNext;
  run(loadUsers);
});
$("policy-select").addEventListener("change", () => run(loadVersion));
$("version-select").addEventListener("change", event => run(() => loadVersion(event.target.value)));
$("new-policy").addEventListener("click", () => {
  $("policy-select").selectedIndex = -1;
  syncPolicyRemoval();
  $("version-select").replaceChildren();
  $("activate").disabled = true;
  $("policy-form").reset();
  $("policy-form").elements.name.focus();
});
$("activate").addEventListener("click", () => run(async () => {
  const selector = $("policy-select");
  const name = selector.selectedOptions[0].textContent;
  const version = Number($("version-select").value);
  if (confirm("启用「" + name + "」v" + version + "？")) {
    await mutate({action: "activate_policy", name, version}, () => loadTemplates(name), "策略版本已启用。");
  }
}));
$("delete-policy").addEventListener("click", () => {
  const policy = selectedPolicy();
  if (!policy || policy.is_default || policy.assigned_accounts > 0) return;
  if (!confirm("删除策略模板「" + policy.name + "」及其全部历史版本？")) return;
  $("delete-policy").disabled = true;
  run(async () => {
    try {
      await mutate({action: "delete_policy", name: policy.name}, loadTemplates, "策略模板已删除。");
    } catch (error) {
      if (signedIn) await loadTemplates().catch(() => {});
      throw error;
    } finally {
      syncPolicyRemoval();
    }
  });
});
$("policy-form").addEventListener("submit", event => {
  event.preventDefault();
  const {name, script} = Object.fromEntries(new FormData(event.currentTarget));
  if (!confirm("发布并启用「" + name + "」的新版本？")) return;
  run(async () => {
    const result = await request("actions", {action: "put_policy", name, script});
    await loadTemplates(name);
    notice("已启用「" + name + "」v" + result.detail + "。");
  }, event.submitter);
});
$("new-audit").addEventListener("click", () => run(loadAudit, $("new-audit")));
$("older-audit").addEventListener("click", () => run(() => loadAudit(auditCursor)));
$("oauth-form").elements.public_url.addEventListener("input", previewCallbacks);
$("reload-oauth").addEventListener("click", () => run(loadOAuth, $("reload-oauth")));
$("oauth-form").addEventListener("submit", event => {
  event.preventDefault();
  const fields = event.currentTarget.elements;
  const oauth = {revision: oauthRevision, public_url: fields.public_url.value};
  for (const provider of providers) {
    oauth[provider] = {
      enabled: fields[provider + "_enabled"].checked,
      client_id: fields[provider + "_id"].value,
      client_secret: fields[provider + "_secret"].value
    };
  }
  run(async () => {
    showOAuth(await request("oauth", oauth));
    notice("OAuth 设置已保存到本地配置并生效。");
  }, event.submitter);
});
run(initialize);
