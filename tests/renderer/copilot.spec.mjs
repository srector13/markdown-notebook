// Copilot panel harness: loads renderer/index.html in Chromium with a stubbed
// window.api and drives the chat the way a person would.
//
// The stub's copilotSend replays a scripted turn through the same event channel
// the backend uses, in the shapes ACP defines (agent_thought_chunk, tool_call,
// tool_call_update, agent_message_chunk, plus the notebook's own permission
// decisions), and can be held part-way so the working state can be checked,
// not just the finished one.
import { createRequire } from 'module';
import * as path from 'path';
import { fileURLToPath } from 'url';
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const require = createRequire(path.join(ROOT, 'package.json'));
const { chromium } = require('@playwright/test');

let passed = 0, failed = 0;
function check(name, cond, extra = '') {
  const ok = !!cond;
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${ok ? '' : '  ' + extra}`);
  ok ? passed++ : failed++;
}

const browser = await chromium.launch(
  process.env.CHROMIUM_PATH ? { executablePath: process.env.CHROMIUM_PATH } : {},
);
const page = await browser.newPage({ viewport: { width: 1400, height: 900 } });
page.on('pageerror', (e) => { console.log('PAGEERROR:', e.message); failed++; });
page.on('console', (m) => { if (m.type() === 'error') console.log('CONSOLE-ERROR:', m.text()); });
page.on('dialog', (d) => d.dismiss());

await page.addInitScript(() => {
  const tree = {
    kind: 'section', name: 'Root', fsPath: '/nb', relPath: '', sections: [], pages: [
      { kind: 'page', name: 'Standup', fsPath: '/nb/Meetings/standup.md', relPath: 'Meetings/standup.md', tags: [], title: 'Standup' },
      { kind: 'page', name: "it's \"quoted\"", fsPath: '/nb/it\'s "quoted".md', relPath: 'it\'s "quoted".md', tags: [], title: "it's quoted" },
    ],
  };
  const up = (u) => ({ type: 'update', update: u });
  window.__calls = { connect: 0, send: [], cancel: 0, newChat: 0, setModel: [], attachBytes: [], external: [] };
  window.__treeReloads = 0;
  // The turn the stub plays: a thought, a search, a refused delete, an edit
  // with a diff, then the answer in two chunks.
  window.__script = [
    up({ sessionUpdate: 'agent_thought_chunk', content: { type: 'text', text: 'Looking for the cutover date.' } }),
    up({ sessionUpdate: 'tool_call', toolCallId: 't1', title: 'Search notes for "cutover"', kind: 'search', status: 'in_progress' }),
    up({ sessionUpdate: 'tool_call_update', toolCallId: 't1', status: 'completed',
         content: [{ type: 'content', content: { type: 'text', text: 'Meetings/standup.md:12' } }] }),
    up({ sessionUpdate: 'tool_call', toolCallId: 't2', title: 'Delete old.md', kind: 'delete', status: 'pending' }),
    { type: 'permission', toolCallId: 't2', allow: false, reason: "Deleting files isn't allowed from the chat." },
    up({ sessionUpdate: 'tool_call_update', toolCallId: 't2', status: 'failed' }),
    up({ sessionUpdate: 'tool_call', toolCallId: 't3', title: 'Edit standup.md', kind: 'edit', status: 'in_progress',
         content: [{ type: 'diff', path: '/nb/Meetings/standup.md', oldText: 'a\nb', newText: 'a\nb\nc\nd' }] }),
    up({ sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: 'We moved it to **Mar 14**' } }),
  ];
  window.__hold = null;         // a promise copilotSend waits on mid-turn
  window.__release = null;
  window.__replies = [];        // queued replies; the last one repeats
  window.__defaultReply = {
    ok: true, mode: 'acp', stopReason: 'end_turn',
    text: 'We moved it to **Mar 14** in the standup.',
    sources: [{ path: 'Meetings/standup.md', line: 12, fsPath: '/nb/Meetings/standup.md' }],
    usage: { questions: 1, used: 36000, size: 200000 },
  };
  window.__noteText = '# Standup\n\nline two\n';
  // Prompts and agents, as the backend would keep them in .flows/.
  window.__flows = [];
  window.__calls.saveFlow = [];
  window.__copilotSettings = { enabled: true, binaryPath: '', model: '', allowWrites: true };

  window.api = {
    platform: 'win32',
    getSettings: async () => ({
      notebookRoot: '/nb', theme: 'dark', defaultPageWidth: 'standard',
      defaultMermaidZoom: 100, ignoreFolders: [], templatesFolder: 'templates',
      attachmentsFolder: 'attachments', author: '', scratchpadFile: 'scratchpad.md',
      autoSaveEnabled: false, spellcheckEnabled: true, keepInTray: true,
      pdfExport: { theme: 'light', pageSize: 'A4', openAfter: true, reveal: false },
      ai: { enabled: false, provider: 'ollama', baseUrl: '', model: '', autocomplete: false },
      copilot: window.__copilotSettings,
      quickCaptureShortcut: '', clipboardCaptureShortcut: '', clipboardCaptureTarget: '',
    }),
    saveSettings: async (s) => s,
    getNotebookTree: async () => { window.__treeReloads++; return tree; },
    readNote: async () => window.__noteText,
    writeNote: async () => true,
    searchNotes: async () => [], getBacklinks: async () => [], listTemplates: async () => [],
    listTrash: async () => [], listNoteHistory: async () => [],
    renderMarkdown: (t) => `<p>${t}</p>`, resolveRelativePath: (a, b) => b,
    onFilesChanged: () => () => {}, onCaptureShortcutFailed: () => {}, onOpenNote: () => {}, onOpenNoteExport: () => {},
    getAppVersion: async () => '1.5.0-beta.17', checkForUpdates: async () => ({ status: 'portable' }),
    aiListModels: async () => ({ ok: false }),
    openExternal: async (url) => { window.__calls.external.push(url); return true; },

    // The surface under test
    onCopilotEvent: (handler) => { window.__emit = handler; return () => {}; },
    copilotConnect: async () => {
      window.__calls.connect++;
      return { ok: true, mode: 'acp', models: [
        { value: 'claude-sonnet-5.5', name: 'Claude Sonnet 5.5' }, { value: 'gpt-5.4', name: 'GPT-5.4' }],
        currentModel: 'claude-sonnet-5.5', modelsFromCli: true, caps: { image: true, embeddedContext: true } };
    },
    copilotSend: async (question, attachments, history, agent) => {
      window.__calls.send.push({ question, attachments, history, agent: agent || null });
      for (const e of window.__script) { window.__emit(e); await new Promise(r => setTimeout(r, 5)); }
      if (window.__hold) await window.__hold;
      return window.__replies.length ? window.__replies.shift() : window.__defaultReply;
    },
    listFlows: async () => JSON.parse(JSON.stringify(window.__flows)),
    saveFlow: async (flow) => {
      window.__calls.saveFlow.push(flow);
      const id = flow.id || flow.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '');
      const saved = { id, kind: flow.kind, name: flow.name, description: flow.description || '', run: flow.kind === 'agent' ? 'now' : (flow.run || 'now'), body: flow.body };
      window.__flows = window.__flows.filter((f) => f.id !== id).concat([saved]);
      return saved;
    },
    deleteFlow: async (id) => { window.__flows = window.__flows.filter((f) => f.id !== id); return true; },
    addExampleFlows: async () => {
      window.__flows = [
        { id: 'tl-dr-at-the-top', kind: 'prompt', name: 'TL;DR at the top', description: 'Summarise the open note', run: 'now', body: 'Read {{note}}. Add a TL;DR at the top.' },
        { id: 'meeting-importer', kind: 'agent', name: 'Meeting importer', description: 'Files meeting overviews', run: 'now', body: 'File the meeting overviews I attach into Meetings.' },
      ];
      return window.__flows;
    },
    copilotCancel: async () => { window.__calls.cancel++; window.__release?.(); return true; },
    copilotNewChat: async () => { window.__calls.newChat++; return true; },
    copilotSetModel: async (value) => {
      window.__calls.setModel.push(value);
      return { ok: true, mode: 'acp', models: [
        { value: 'claude-sonnet-5.5', name: 'Claude Sonnet 5.5' }, { value: 'gpt-5.4', name: 'GPT-5.4' }],
        currentModel: value, modelsFromCli: true };
    },
    copilotUsage: async () => ({ usage: { questions: 3, used: 36000, size: 200000 }, model: 'claude-sonnet-5.5', mode: 'acp' }),
    copilotPickFiles: async () => ([{ id: 'a1', name: 'cutover-call.docx', path: '/inbox/cutover-call.docx', size: 24576,
      kind: 'document', mime: 'application/docx', converted: '/inbox/cutover-call.docx.md' }]),
    copilotAttachBytes: async (name, buffer) => {
      window.__calls.attachBytes.push({ name, size: buffer.byteLength });
      return { id: 'd-' + name, name, path: '/inbox/' + name, size: buffer.byteLength, kind: 'text', mime: 'text/plain' };
    },
    copilotCheck: async () => ([
      { label: 'Command', value: 'copilot', problem: false },
      { label: 'Connection', value: 'not found', problem: true },
    ]),
  };
});

await page.goto(`file://${path.join(ROOT, 'renderer', 'index.html')}`);
await page.waitForTimeout(400);

const visible = (sel) => page.evaluate((s) => {
  const el = document.querySelector(s);
  if (!el) return false;
  const r = el.getBoundingClientRect();
  return r.width > 0 && r.height > 0 && getComputedStyle(el).display !== 'none' && !el.closest('[hidden]');
}, sel);

// --- the entry point is gated on the setting -------------------------------

check('the toolbar button shows when Copilot is enabled', await visible('#btn-copilot'));
await page.evaluate(() => { appSettings.copilot = { enabled: false }; syncCopilotAvailability(); });
check('and hides when it is not', !(await visible('#btn-copilot')));
check('the drawer does not stay parked on a hidden view', await page.evaluate(() => drawerTab !== 'copilot'));
await page.evaluate(() => { appSettings.copilot = { enabled: true, allowWrites: true }; syncCopilotAvailability(); });

// --- opening the chat connects and fills the model list --------------------

check('the chat header buttons are hidden on other tabs', !(await visible('#copilot-usage-btn')));
await page.evaluate(() => window.openDrawerView('copilot'));
await page.waitForTimeout(200);
check('the drawer opens onto the chat', await visible('#drawer-copilot-view'));
check('the header names the view', await page.evaluate(() => document.getElementById('drawer-title').textContent === 'Copilot'));
check('the chat header buttons appear on the chat tab', await visible('#copilot-usage-btn') && await visible('#copilot-new-btn'));
check('opening the chat connects once', await page.evaluate(() => window.__calls.connect === 1));
check('the model list comes from the CLI, with a default', await page.evaluate(() =>
  [...document.querySelectorAll('#copilot-model option')].map(o => o.value).join(',') === ',claude-sonnet-5.5,gpt-5.4'));
check('the current model is selected', await page.evaluate(() => document.getElementById('copilot-model').value === 'claude-sonnet-5.5'));
check('the composer sits at the bottom of the drawer', await page.evaluate(() => {
  const view = document.getElementById('drawer-copilot-view').getBoundingClientRect();
  return document.querySelector('.copilot-composer').getBoundingClientRect().bottom > view.bottom - 60;
}));
check('the Ask button is not covered by the floating preview controls', await page.evaluate(() => {
  const r = document.getElementById('copilot-send').getBoundingClientRect();
  return document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2)?.closest('#copilot-send');
}));

// --- attaching --------------------------------------------------------------

await page.click('#copilot-attach');
await page.waitForTimeout(100);
check('a picked file appears as a chip', await page.evaluate(() =>
  document.querySelector('#copilot-atts .copilot-att .n')?.textContent === 'cutover-call.docx'));
check('a converted document says so on its chip', await page.evaluate(() =>
  document.querySelector('#copilot-atts .copilot-att .t')?.textContent === '→ Markdown'));

// A file dropped on the panel arrives as bytes, the only form a drop has here.
await page.evaluate(() => {
  const dt = new DataTransfer();
  dt.items.add(new File(['a,b\n1,2'], 'data.csv', { type: 'text/csv' }));
  const view = document.getElementById('drawer-copilot-view');
  view.dispatchEvent(new DragEvent('dragover', { dataTransfer: dt, bubbles: true, cancelable: true }));
  view.dispatchEvent(new DragEvent('drop', { dataTransfer: dt, bubbles: true, cancelable: true }));
});
await page.waitForTimeout(200);
check('a dropped file is sent to the backend as bytes', await page.evaluate(() =>
  window.__calls.attachBytes.length === 1 && window.__calls.attachBytes[0].name === 'data.csv' && window.__calls.attachBytes[0].size === 7));
check('and joins the chips', await page.evaluate(() => document.querySelectorAll('#copilot-atts .copilot-att').length === 2));

await page.click('#copilot-atts .copilot-att:last-child .x');
check('a chip can be removed', await page.evaluate(() => document.querySelectorAll('#copilot-atts .copilot-att').length === 1));

// --- a turn, held part-way so the working state can be seen ----------------

await page.evaluate(() => { window.__hold = new Promise(r => { window.__release = r; }); });
await page.fill('#copilot-input', 'when is the cutover?');
await page.click('#copilot-send');
await page.waitForTimeout(250);

check('the question reaches the backend with its attachment', await page.evaluate(() =>
  window.__calls.send.length === 1 && window.__calls.send[0].question === 'when is the cutover?'
  && window.__calls.send[0].attachments.map(a => a.name).join() === 'cutover-call.docx'));
check('the attachment moves from the composer onto the question', await page.evaluate(() =>
  document.querySelectorAll('#copilot-atts .copilot-att').length === 0
  && document.querySelector('.copilot-user .copilot-att .n')?.textContent === 'cutover-call.docx'));
check('the input is cleared', await page.evaluate(() => document.getElementById('copilot-input').value === ''));
check('the waiting dots give way once work starts', await page.evaluate(() => !document.querySelector('.copilot-turnbox .copilot-waiting')));
check('while working, the send button becomes Stop', await page.evaluate(() =>
  document.getElementById('copilot-send').classList.contains('stop')));
check('while working, the model cannot be switched', await page.evaluate(() =>
  document.getElementById('copilot-model').disabled));

const cards = () => page.evaluate(() => [...document.querySelectorAll('.copilot-turnbox .cp-card')].map(c => ({
  kind: c.dataset.kind, title: c.querySelector('.tt').textContent, open: c.classList.contains('open'),
  status: c.dataset.status, blocked: c.classList.contains('blocked'), meta: c.querySelector('.meta').textContent.trim(),
  body: c.querySelector('.cp-card-b').textContent,
})));
let now = await cards();
check('one card per step, in order', now.map(c => c.kind).join() === 'think,search,delete,edit', JSON.stringify(now.map(c => c.kind)));
check('cards are open while Copilot works', now.every(c => c.open));
check('the reasoning card shows the reasoning', now[0].body.includes('Looking for the cutover date'));
check('reasoning ends when the tool work starts', now[0].title.startsWith('Thought for'));
check('a finished step shows as finished', now[1].status === 'completed');
check('a tool card shows what the tool returned', now[1].body.includes('Meetings/standup.md:12'));
check('an edit still running shows as running', now[3].status === 'in_progress');
check('an edit shows the size of its change', now[3].meta === '+2 −0', now[3].meta);
check('a refused step is marked and says why', now[2].blocked && now[2].body.includes("isn't allowed"));
check('the answer streams in before the turn ends', await page.evaluate(() =>
  document.querySelector('.copilot-turnbox .copilot-answer strong')?.textContent === 'Mar 14'));

// Stop.
await page.click('#copilot-send');
await page.waitForTimeout(250);
check('Stop asks the backend to cancel', await page.evaluate(() => window.__calls.cancel === 1));

// The stub releases on cancel with the default reply: the turn finishes.
now = await cards();
check('when done, the cards collapse', now.filter(c => !c.blocked).every(c => !c.open));
check('a refused step stays open, because it explains the answer', now.find(c => c.blocked)?.open === true);
check('the send button is Ask again', await page.evaluate(() => !document.getElementById('copilot-send').classList.contains('stop')));
check('the final answer replaces the streamed one', await page.evaluate(() =>
  document.querySelector('.copilot-turnbox .copilot-answer').textContent.includes('in the standup.')));
check('the answer comes after the cards', await page.evaluate(() =>
  document.querySelector('.copilot-turnbox').lastElementChild.classList.contains('copilot-answer')));
check('the cited note is offered as a target', await page.evaluate(() =>
  document.querySelector('.copilot-source span')?.textContent === 'Meetings/standup.md:12'));

// Reopen a collapsed card.
await page.click('.copilot-turnbox .cp-card[data-kind="search"] .cp-card-h');
check('a collapsed card opens again on click', await page.evaluate(() =>
  document.querySelector('.cp-card[data-kind="search"]').classList.contains('open')));

await page.click('.copilot-source');
await page.waitForTimeout(350);
check('clicking a source opens that note', await page.evaluate(() => activeNote === '/nb/Meetings/standup.md'));
check('the notebook is reloaded in case a note was written', await page.evaluate(() => window.__treeReloads > 1));

// --- model and usage ----------------------------------------------------------

await page.selectOption('#copilot-model', 'gpt-5.4');
await page.waitForTimeout(150);
check('choosing a model tells the backend', await page.evaluate(() => window.__calls.setModel.join() === 'gpt-5.4'));
check('and the choice sticks', await page.evaluate(() => document.getElementById('copilot-model').value === 'gpt-5.4'));

await page.click('#copilot-usage-btn');
await page.waitForTimeout(150);
check('usage opens', await visible('#copilot-usage-pop'));
check('usage shows questions and context, as the CLI reports them', await page.evaluate(() => {
  const t = document.getElementById('copilot-usage-pop').textContent;
  return t.includes('Questions asked') && t.includes('3') && t.includes('36.0k of 200k tokens');
}));
check('usage says the monthly allowance lives on GitHub', await page.evaluate(() =>
  document.getElementById('copilot-usage-pop').textContent.includes('premium-request allowance')));
await page.click('#copilot-usage-link');
check('and links there', await page.evaluate(() => window.__calls.external[0] === 'https://github.com/settings/copilot'));
await page.mouse.click(600, 400);
await page.waitForTimeout(80);
check('usage closes on an outside click', !(await visible('#copilot-usage-pop')));

// --- a stopped turn -----------------------------------------------------------

await page.evaluate(() => {
  window.__script = [{ type: 'update', update: { sessionUpdate: 'tool_call', toolCallId: 'x1', title: 'Read big.md', kind: 'read', status: 'in_progress' } }];
  window.__replies = [{ ok: true, mode: 'acp', stopReason: 'cancelled', text: '', sources: [] }];
  window.__hold = null;
});
await page.fill('#copilot-input', 'read everything');
await page.press('#copilot-input', 'Enter');
await page.waitForTimeout(250);
check('a cancelled turn says it stopped', await page.evaluate(() =>
  [...document.querySelectorAll('.copilot-stopped')].some(e => e.textContent === 'Stopped.')));
check('and marks its unfinished step as stopped', await page.evaluate(() => {
  const last = [...document.querySelectorAll('.cp-card[data-kind="read"]')].pop();
  return last?.dataset.status === 'cancelled';
}));

// --- an old CLI ---------------------------------------------------------------

await page.evaluate(() => {
  window.__script = [];
  window.__replies = [
    { ok: false, mode: 'prompt', retryLegacy: true, error: "error: unknown option '--acp'" },
    { ok: true, mode: 'prompt', stopReason: 'end_turn', text: 'Answered the old way.', sources: [] },
  ];
});
await page.fill('#copilot-input', 'old cli?');
await page.press('#copilot-input', 'Enter');
await page.waitForTimeout(300);
check('a CLI without live progress is retried the basic way', await page.evaluate(() =>
  window.__calls.send.slice(-2).every(c => c.question === 'old cli?')));
check('and the answer still arrives', await page.evaluate(() =>
  [...document.querySelectorAll('.copilot-answer')].some(a => a.textContent.includes('Answered the old way'))));
check('with a note saying why there is no live progress', await page.evaluate(() =>
  !!document.querySelector('.copilot-notice')?.textContent.includes('Live progress')));

// --- failure, and untrusted output --------------------------------------------

await page.evaluate(() => { window.__replies = [{ ok: false, error: "'copilot' was not found." }]; });
await page.fill('#copilot-input', 'anything?');
await page.press('#copilot-input', 'Enter');
await page.waitForTimeout(250);
check('a failure is shown as a failure', await page.evaluate(() =>
  [...document.querySelectorAll('.copilot-error')].some(e => e.textContent.includes('was not found'))));
check('the Ask button comes back after a failure', await page.evaluate(() =>
  !document.getElementById('copilot-send').classList.contains('stop')));

await page.evaluate(() => {
  window.__script = [{ type: 'update', update: { sessionUpdate: 'agent_message_chunk',
    content: { type: 'text', text: '<img src=x onerror="window.__pwned=1">' } } }];
  window.__replies = [{ ok: true, mode: 'acp', stopReason: 'end_turn',
    text: 'Done. <img src=x onerror="window.__pwned = 1">',
    sources: [{ path: "it's \"quoted\".md", line: 3, fsPath: "/nb/it's \"quoted\".md" }] }];
});
await page.fill('#copilot-input', 'go');
await page.press('#copilot-input', 'Enter');
await page.waitForTimeout(350);
check('neither the stream nor the answer can run script', await page.evaluate(() => !window.__pwned));
await page.evaluate(() => [...document.querySelectorAll('.copilot-source')].pop().click());
await page.waitForTimeout(300);
check('a source with quotes in its name still opens', await page.evaluate(() => activeNote === '/nb/it\'s "quoted".md'));

// --- keys ---------------------------------------------------------------------

const before = await page.evaluate(() => window.__calls.send.length);
await page.fill('#copilot-input', 'line one');
await page.press('#copilot-input', 'Shift+Enter');
check('Shift+Enter does not send', await page.evaluate((n) => window.__calls.send.length === n, before));
await page.fill('#copilot-input', '   ');
await page.press('#copilot-input', 'Enter');
check('an empty question is not sent', await page.evaluate((n) => window.__calls.send.length === n, before));

// --- prompts and agents ------------------------------------------------------

const menuItems = () => page.evaluate(() =>
  Array.from(document.querySelectorAll('#tab-context-menu .dropdown-item')).map((d) => d.textContent.trim()));
const idle = () => page.waitForFunction(() => !copilotBusy);
await page.evaluate(() => hideTabContextMenu());

await page.click('#copilot-flows-btn');
check('with no flows, the bolt menu offers the examples and the manager', await menuItems().then((items) =>
  items.includes('Add the two examples') && items.includes('Manage prompts and agents…')), JSON.stringify(await menuItems()));
await page.evaluate(() => hideTabContextMenu());

await page.evaluate(() => { const i = document.getElementById('copilot-input'); i.value = ''; i.focus(); });
await page.keyboard.press('/');
check('"/" in an empty box opens the flows menu instead of typing', await page.evaluate(() =>
  !!document.getElementById('tab-context-menu') && document.getElementById('copilot-input').value === ''));
await page.evaluate(() => hideTabContextMenu());
await page.evaluate(() => { const i = document.getElementById('copilot-input'); i.value = 'a'; i.focus(); i.setSelectionRange(1, 1); });
await page.keyboard.press('/');
check('"/" after text is just a slash', await page.evaluate(() =>
  document.getElementById('copilot-input').value === 'a/' && !document.getElementById('tab-context-menu')));
await page.evaluate(() => { document.getElementById('copilot-input').value = ''; });

// The manager
await page.evaluate(() => showFlowsModal());
await page.waitForTimeout(100);
check('the manager opens on its explanation when there are no flows', await page.evaluate(() =>
  document.getElementById('flows-modal').classList.contains('active') &&
  !document.getElementById('flows-empty').hidden && document.getElementById('flows-form').hidden &&
  !document.getElementById('flows-add-examples').hidden));
await page.click('#flows-add-examples');
await page.waitForTimeout(150);
check('adding the examples lists one prompt and one agent', await page.evaluate(() =>
  document.querySelectorAll('#flows-list .flows-item').length === 2 &&
  Array.from(document.querySelectorAll('#flows-list .flows-group')).map((g) => g.textContent).join() === 'Prompts,Agents'));
check('and they are in the chat straight away', await page.evaluate(() =>
  copilotFlows.map((f) => f.id).join() === 'tl-dr-at-the-top,meeting-importer'));

await page.click('#flows-new-prompt');
check('+ Prompt opens an empty prompt form with the placeholder help', await page.evaluate(() =>
  !document.getElementById('flows-form').hidden && document.getElementById('flows-name').value === '' &&
  document.querySelector('input[name="flows-kind"][value="prompt"]').checked &&
  !document.getElementById('flows-run-group').hidden &&
  document.getElementById('flows-hint').textContent.includes('{{note}}')));
await page.click('#flows-save');
check('saving without a name is refused', await page.evaluate(() => window.__calls.saveFlow.length === 0));
await page.fill('#flows-name', 'Action items');
await page.fill('#flows-description', 'Pull the action items out');
await page.selectOption('#flows-run', 'edit');
await page.fill('#flows-body', 'List the action items in {{title}} ({{note}}) as of {{date}}.');
await page.click('#flows-save');
await page.waitForTimeout(150);
check('saving sends the form to the backend', await page.evaluate(() => {
  const f = window.__calls.saveFlow.at(-1);
  return f && f.id === null && f.kind === 'prompt' && f.name === 'Action items' && f.run === 'edit' && f.body.includes('{{title}}');
}));
check('the saved prompt is selected in the list', await page.evaluate(() =>
  document.querySelector('#flows-list .flows-item.active')?.dataset.id === 'action-items' &&
  !document.getElementById('flows-delete').hidden));
await page.click('.flows-item[data-id="meeting-importer"]');
check('an agent hides "When chosen" and explains how it runs', await page.evaluate(() =>
  document.getElementById('flows-run-group').hidden &&
  document.getElementById('flows-hint').textContent.includes('every question')));
await page.evaluate(() => hideFlowsModal());
await page.click('#copilot-flows-btn');
check('the bolt menu lists prompts, then agents, then the manager', await menuItems().then((items) =>
  JSON.stringify(items.slice(0, 3)) === JSON.stringify(['Action items', 'TL;DR at the top', 'Meeting importer']) &&
  items.at(-1) === 'Manage prompts and agents…'), JSON.stringify(await menuItems()));
await page.evaluate(() => hideTabContextMenu());

// A prompt that needs the open note refuses to run without one.
await page.evaluate(() => closeNoteCanvas());
const sentBefore = await page.evaluate(() => window.__calls.send.length);
await page.evaluate(() => copilotUseFlow('tl-dr-at-the-top'));
await page.waitForTimeout(100);
check('a {{note}} prompt with no note open is refused, not sent', await page.evaluate((n) =>
  window.__calls.send.length === n && /Open a note first/.test(document.getElementById('app-toast')?.textContent || ''), sentBefore));

await page.evaluate(() => openNote('/nb/Meetings/standup.md'));
await page.waitForTimeout(150);
await page.evaluate(() => copilotUseFlow('tl-dr-at-the-top'));
await idle();
check('a "run now" prompt is sent with the open note filled in', await page.evaluate(() =>
  window.__calls.send.at(-1).question === 'Read Meetings/standup.md. Add a TL;DR at the top.'));
check('the question bubble names the prompt and folds its text away', await page.evaluate(() => {
  const b = Array.from(document.querySelectorAll('.copilot-user')).at(-1);
  return b.querySelector('.copilot-flow-tag.prompt')?.textContent.includes('TL;DR at the top') &&
    !!b.querySelector('details.copilot-flow-text');
}));

await page.evaluate(() => copilotUseFlow('action-items'));
check('an "edit first" prompt fills the box with every placeholder filled', await page.evaluate(() => {
  const v = document.getElementById('copilot-input').value;
  return /^List the action items in Standup \(Meetings\/standup\.md\) as of \d{4}-\d{2}-\d{2}\.$/.test(v);
}), await page.evaluate(() => document.getElementById('copilot-input').value));
const sentCount = await page.evaluate(() => window.__calls.send.length);
check('and does not send it', await page.evaluate((n) => window.__calls.send.length === n, sentCount));
await page.evaluate(() => { document.getElementById('copilot-input').value = ''; });

// Agents stay on.
await page.evaluate(() => copilotUseFlow('meeting-importer'));
check('switching an agent on shows it in the composer', await page.evaluate(() =>
  !document.getElementById('copilot-agent').hidden &&
  document.querySelector('#copilot-agent .copilot-agent-chip .n').textContent === 'Meeting importer'));
await page.fill('#copilot-input', 'Here are the overviews');
await page.click('#copilot-send');
await idle();
check('the agent goes with the question', await page.evaluate(() => {
  const a = window.__calls.send.at(-1).agent;
  return a && a.name === 'Meeting importer' && a.body.includes('meeting overviews');
}));
await page.fill('#copilot-input', 'And another');
await page.click('#copilot-send');
await idle();
check('and with the next one too', await page.evaluate(() => window.__calls.send.at(-1).agent?.name === 'Meeting importer'));
await page.click('#copilot-flows-btn');
check('the menu ticks the agent that is on', await page.evaluate(() =>
  Array.from(document.querySelectorAll('#tab-context-menu .dropdown-item.checked')).map((d) => d.textContent).join().includes('Meeting importer')));
await page.evaluate(() => hideTabContextMenu());
await page.click('#copilot-agent .x');
await page.fill('#copilot-input', 'Plain question');
await page.click('#copilot-send');
await idle();
check('× switches the agent off', await page.evaluate(() =>
  document.getElementById('copilot-agent').hidden && window.__calls.send.at(-1).agent === null));

// Editing an agent that is on updates what it sends.
await page.evaluate(() => copilotUseFlow('meeting-importer'));
await page.evaluate(() => showFlowsModal('meeting-importer'));
await page.fill('#flows-body', 'New instructions.');
await page.click('#flows-save');
await page.waitForTimeout(150);
await page.evaluate(() => hideFlowsModal());
check('an edited agent that is on sends its new instructions', await page.evaluate(() => copilotAgent?.body === 'New instructions.'));

// Deleting needs a yes.
await page.evaluate(() => showFlowsModal('action-items'));
await page.click('#flows-delete');  // the page's dialog handler says no
await page.waitForTimeout(100);
check('deleting asks first', await page.evaluate(() => window.__flows.some((f) => f.id === 'action-items')));
await page.evaluate(() => { window.__realConfirm = window.confirm; window.confirm = () => true; });
await page.click('#flows-delete');
await page.waitForTimeout(150);
await page.evaluate(() => { window.confirm = window.__realConfirm; });
check('and then removes it from the manager and the chat', await page.evaluate(() =>
  !window.__flows.some((f) => f.id === 'action-items') &&
  !document.querySelector('.flows-item[data-id="action-items"]') &&
  !copilotFlows.some((f) => f.id === 'action-items')));
await page.evaluate(() => hideFlowsModal());

// --- the open note follows Copilot's edits ---------------------------------------

await page.evaluate(async () => { await openNote('/nb/Meetings/standup.md'); setViewMode('edit'); });
await page.evaluate(async () => { window.__noteText = '> **TL;DR:** short.\n\n# Standup\n\nline two\n'; await refreshNotebook(false); });
check('a change on disk shows in the editor when nothing is unsaved', await page.evaluate(() =>
  document.getElementById('note-editor').value.startsWith('> **TL;DR:**') && noteContent === noteOriginalContent));
await page.evaluate(async () => {
  const ed = document.getElementById('note-editor');
  ed.value += 'typed here\n';
  ed.dispatchEvent(new Event('input'));
  window.__noteText = 'someone else\n';
  await refreshNotebook(false);
});
check('but never overwrites unsaved typing', await page.evaluate(() =>
  document.getElementById('note-editor').value.includes('typed here')));
await page.evaluate(() => { noteContent = noteOriginalContent; setViewMode('preview'); });

// --- a new conversation -------------------------------------------------------

await page.click('#copilot-new-btn');
await page.waitForTimeout(150);
check('New conversation tells the backend', await page.evaluate(() => window.__calls.newChat === 1));
check('and empties the transcript', await page.evaluate(() =>
  document.querySelectorAll('.copilot-turn, .copilot-turnbox').length === 0 && !!document.getElementById('copilot-intro')));
check('and switches the agent off', await page.evaluate(() =>
  copilotAgent === null && document.getElementById('copilot-agent').hidden));
check('and the empty chat offers the user\'s flows again', await page.evaluate(() =>
  document.querySelectorAll('#copilot-intro .copilot-flow-chip').length === 2));

// --- the connection check ------------------------------------------------------

await page.evaluate(() => window.copilotRunCheck());
await page.waitForTimeout(250);
check('the check renders every finding', await page.evaluate(() =>
  document.querySelectorAll('#copilot-diag-rows tr').length === 2));
check('a problem finding is marked as one', await page.evaluate(() =>
  document.querySelectorAll('#copilot-diag-rows tr')[1].classList.contains('is-problem')));

await browser.close();
console.log(`\n${failed ? `${failed} FAILED, ` : ''}${passed} passed`);
process.exit(failed ? 1 : 0);
