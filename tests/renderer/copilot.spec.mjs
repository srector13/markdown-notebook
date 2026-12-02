// Copilot chat harness: loads renderer/index.html in Chromium with a stubbed
// window.api and drives the chat the way a person would.
//
// What's worth pinning here is the part that makes the feature more than a
// chat box: an answer's citations become real targets that open the cited note
// at the cited line. The CLI itself is stubbed — this is about what the panel
// does with what comes back, including when what comes back is wrong.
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
      { kind: 'page', name: 'Standup', fsPath: '/nb/Meetings/standup.md',
        relPath: 'Meetings/standup.md', tags: [], title: 'Standup' },
      { kind: 'page', name: "it's \"quoted\"", fsPath: '/nb/it\'s "quoted".md',
        relPath: 'it\'s "quoted".md', tags: [], title: "it's quoted" },
    ],
  };

  window.__copilotCalls = [];
  window.__copilotReply = {
    ok: true,
    text: 'We discussed it in the **January** standup.',
    sources: [{ path: 'Meetings/standup.md', line: 12, fsPath: '/nb/Meetings/standup.md' }],
  };
  window.__openedExternally = [];
  window.__treeReloads = 0;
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
    readNote: async () => '# Standup\n\nline two\n',
    writeNote: async () => true,
    searchNotes: async () => [],
    getBacklinks: async () => [],
    listTemplates: async () => [],
    listTrash: async () => [],
    listNoteHistory: async () => [],
    renderMarkdown: (t) => `<p>${t}</p>`,
    resolveRelativePath: (a, b) => b,
    onFilesChanged: () => () => {},
    onCaptureShortcutFailed: () => {},
    onOpenNote: () => {},
    onOpenNoteExport: () => {},
    getAppVersion: async () => '1.5.0-beta.16',
    checkForUpdates: async () => ({ status: 'portable' }),
    aiListModels: async () => ({ ok: false }),
    openExternal: async (url) => { window.__openedExternally.push(url); return true; },

    // The surface under test
    copilotAsk: async (question, history) => {
      window.__copilotCalls.push({ question, history });
      return window.__copilotReply;
    },
    copilotCheck: async () => ([
      { label: 'Command', value: 'copilot', problem: false },
      { label: 'Test question', value: 'not found', problem: true },
    ]),
  };
});

await page.goto(`file://${path.join(ROOT, 'renderer', 'index.html')}`);
await page.waitForTimeout(400);

// --- the entry point is gated on the setting -----------------------------

const buttonShown = () => page.evaluate(() =>
  document.getElementById('btn-copilot').style.display !== 'none');
check('the toolbar button shows when Copilot is enabled', await buttonShown());

await page.evaluate(() => {
  appSettings.copilot = { enabled: false };
  syncCopilotAvailability();
});
check('and hides when it is not', !(await buttonShown()));
check('the drawer does not stay parked on a hidden view', await page.evaluate(() => drawerTab !== 'copilot'));
await page.evaluate(() => {
  appSettings.copilot = { enabled: true, allowWrites: true };
  syncCopilotAvailability();
});

// --- asking a question ---------------------------------------------------

await page.evaluate(() => window.openDrawerView('copilot'));
await page.waitForTimeout(120);

check('the drawer opens onto the chat', await page.evaluate(() =>
  !document.getElementById('right-drawer').classList.contains('collapsed')
  && getComputedStyle(document.getElementById('drawer-copilot-view')).display !== 'none'));
// The floating preview controls sit in the same corner as the composer.
check('the Ask button is not covered by the floating preview controls',
  await page.evaluate(() => {
    const btn = document.getElementById('copilot-send').getBoundingClientRect();
    const hit = document.elementFromPoint(btn.x + btn.width / 2, btn.y + btn.height / 2);
    return hit && hit.id === 'copilot-send';
  }));
check('the chat is laid out as a column so the composer sits at the bottom',
  await page.evaluate(() => {
    const view = document.getElementById('drawer-copilot-view');
    const composer = document.querySelector('.copilot-composer');
    return getComputedStyle(view).display === 'flex'
      && composer.getBoundingClientRect().bottom > view.getBoundingClientRect().bottom - 80;
  }));
check('the header names the view', await page.evaluate(() =>
  document.getElementById('drawer-title').textContent === 'Copilot'));
check('the other two views are hidden', await page.evaluate(() =>
  getComputedStyle(document.getElementById('drawer-outline-view')).display === 'none'
  && getComputedStyle(document.getElementById('drawer-search-view')).display === 'none'));

await page.fill('#copilot-input', 'where did we talk about claims?');
await page.click('#copilot-send');
await page.waitForTimeout(300);

check('the question reaches the backend', await page.evaluate(() =>
  window.__copilotCalls.length === 1
  && window.__copilotCalls[0].question === 'where did we talk about claims?'));
check('the first question carries no history', await page.evaluate(() =>
  window.__copilotCalls[0].history.length === 0));
check('the input is cleared so the question is not asked twice',
  await page.evaluate(() => document.getElementById('copilot-input').value === ''));
check('the question appears in the transcript', await page.evaluate(() =>
  document.querySelector('.copilot-user')?.textContent.includes('claims')));
check('the answer is rendered as markdown, not escaped', await page.evaluate(() =>
  !!document.querySelector('.copilot-assistant strong')));
check('the thinking placeholder is gone once the answer lands',
  await page.evaluate(() => !document.querySelector('.copilot-pending')));
check('the intro hint gives way to the conversation',
  await page.evaluate(() => !document.getElementById('copilot-intro')));

// --- the citations are the point -----------------------------------------

check('the cited note is offered as a target', await page.evaluate(() =>
  document.querySelectorAll('.copilot-source').length === 1));
check('the citation is labelled with its path and line', await page.evaluate(() =>
  document.querySelector('.copilot-source span').textContent === 'Meetings/standup.md:12'));

await page.click('.copilot-source');
await page.waitForTimeout(350);
check('clicking a citation opens that note', await page.evaluate(() =>
  activeNote === '/nb/Meetings/standup.md'));

// --- the thread ----------------------------------------------------------

await page.fill('#copilot-input', 'and what did we decide?');
await page.click('#copilot-send');
await page.waitForTimeout(300);
check('the follow-up carries the thread', await page.evaluate(() => {
  const history = window.__copilotCalls[1].history;
  return history.length === 2 && history[0].role === 'user' && history[1].role === 'assistant';
}));
check('both exchanges are on screen', await page.evaluate(() =>
  document.querySelectorAll('.copilot-user').length === 2
  && document.querySelectorAll('.copilot-assistant').length === 2));

// A written note has to show up in the tree, or "file this away" looks like it
// did nothing.
check('the notebook is reloaded in case a note was written', await page.evaluate(() =>
  window.__treeReloads > 1));

await page.evaluate(() => window.copilotClear());
await page.waitForTimeout(100);
check('clearing empties the transcript and the thread', await page.evaluate(() =>
  document.querySelectorAll('.copilot-turn').length === 0 && copilotHistory.length === 0));
check('clearing brings the intro back', await page.evaluate(() =>
  !!document.getElementById('copilot-intro')));

// --- an answer with nothing to cite --------------------------------------

await page.evaluate(() => {
  window.__copilotReply = { ok: true, text: 'Nothing in your notes covers that.', sources: [] };
});
await page.fill('#copilot-input', 'anything about pelicans?');
await page.click('#copilot-send');
await page.waitForTimeout(300);
check('an answer with no sources shows no sources block', await page.evaluate(() =>
  !document.querySelector('.copilot-sources')));

// --- failure is visible, and the panel stays usable ----------------------

await page.evaluate(() => {
  window.__copilotReply = { ok: false, error: "'copilot' was not found." };
});
await page.fill('#copilot-input', 'anything?');
await page.click('#copilot-send');
await page.waitForTimeout(300);
check('a failure is shown as a failure', await page.evaluate(() =>
  document.querySelector('.copilot-error')?.textContent.includes('was not found')));

// Nothing should have gone wrong before this point.
check('no turn before it ended in an error', await page.evaluate(() =>
  document.querySelectorAll('.copilot-error').length === 1));
check('a failure is not recorded as part of the conversation', await page.evaluate(() =>
  copilotHistory.length === 2));
check('the Ask button comes back after a failure', await page.evaluate(() =>
  !document.getElementById('copilot-send').hasAttribute('disabled')));

// --- the answer is a language model's output, not markup we trust --------

await page.evaluate(() => {
  window.__copilotReply = {
    ok: true,
    text: 'Done. <img src=x onerror="window.__pwned = 1">',
    sources: [{ path: 'Meetings/standup.md', line: 1, fsPath: '/nb/Meetings/standup.md' }],
  };
});
await page.fill('#copilot-input', 'go');
await page.click('#copilot-send');
await page.waitForTimeout(400);
check('an answer cannot run script in the app', await page.evaluate(() => !window.__pwned));

// A citation whose label carries a quote must not break out of the handler.
await page.evaluate(() => {
  window.__copilotReply = {
    ok: true,
    text: 'See here.',
    sources: [{ path: "it's \"quoted\".md", line: 3, fsPath: "/nb/it's \"quoted\".md" }],
  };
});
await page.fill('#copilot-input', 'go again');
await page.click('#copilot-send');
await page.waitForTimeout(300);
check('a citation with quotes in its name still renders one target', await page.evaluate(() => {
  const bubbles = document.querySelectorAll('.copilot-assistant');
  const last = bubbles[bubbles.length - 1];
  return last.querySelectorAll('.copilot-source').length === 1
    && last.querySelector('.copilot-source span').textContent === 'it\'s "quoted".md:3';
}));

// A citation's handler must survive a name that would break a quoted string.
await page.click('.copilot-assistant:last-of-type .copilot-source');
await page.waitForTimeout(300);
check('and that citation still opens its note',
  await page.evaluate(() => activeNote === '/nb/it\'s "quoted".md'));

// --- Enter sends, Shift+Enter does not -----------------------------------

const before = await page.evaluate(() => window.__copilotCalls.length);
await page.fill('#copilot-input', 'line one');
await page.press('#copilot-input', 'Shift+Enter');
await page.waitForTimeout(100);
check('Shift+Enter does not send', await page.evaluate((n) =>
  window.__copilotCalls.length === n, before));
await page.press('#copilot-input', 'Enter');
await page.waitForTimeout(300);
check('Enter sends', await page.evaluate((n) => window.__copilotCalls.length === n + 1, before));

// An empty box must not fire a turn at the CLI.
const sent = await page.evaluate(() => window.__copilotCalls.length);
await page.fill('#copilot-input', '   ');
await page.click('#copilot-send');
await page.waitForTimeout(150);
check('an empty question is not sent', await page.evaluate((n) =>
  window.__copilotCalls.length === n, sent));

// --- the connection check ------------------------------------------------

await page.evaluate(() => window.copilotRunCheck());
await page.waitForTimeout(250);
check('the check renders every finding', await page.evaluate(() =>
  document.querySelectorAll('#copilot-diag-rows tr').length === 2));
check('a problem finding is marked as one', await page.evaluate(() => {
  const rows = document.querySelectorAll('#copilot-diag-rows tr');
  return !rows[0].classList.contains('is-problem') && rows[1].classList.contains('is-problem');
}));
check('findings are inserted as text, not markup', await page.evaluate(() =>
  document.querySelectorAll('#copilot-diag-rows td')[1].textContent === 'copilot'));

await browser.close();
console.log(`\n${failed ? `${failed} FAILED, ` : ''}${passed} passed`);
process.exit(failed ? 1 : 0);
