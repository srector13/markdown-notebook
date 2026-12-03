# GitHub Copilot chat

Markdown Notebook can put a chat panel beside your notes, answered by the
**GitHub Copilot CLI** running on your own machine with your notebook folder as
its working directory. Because the agent can read and write files in that
folder, one mechanism covers both halves of what you'd want from it:

- **Finding things.** *"Where did we talk about the claims migration?"* — it
  searches the notes and answers, with links back to the notes it used.
- **Filing things.** *"Take the notes in `C:\Temp\call.txt` and put them in my
  meetings notebook"* — it writes the note itself.

## What you need

1. **The Copilot CLI.** Installed one of these ways:

   ```
   winget install GitHub.Copilot
   npm install -g @github/copilot
   brew install copilot-cli
   ```

   The command is `copilot`. Check it with `copilot --banner` in a terminal.

2. **An active GitHub Copilot subscription.** The CLI signs in on its own
   (`/login` the first time you run it interactively), or reads a fine-grained
   personal access token with the **Copilot Requests** permission from
   `GH_TOKEN` or `GITHUB_TOKEN`.

   If your employer administers your GitHub account, an organisation or
   enterprise owner can switch the CLI off; there is nothing the app can do
   about that.

3. **Trust the notebook folder once.** The first time the CLI runs in a folder
   it asks whether the folder is trusted. Do that once, in a terminal, before
   using the panel:

   ```
   cd "C:\path\to\your notebook"
   copilot
   ```

   Answer yes, then `/exit`. Skipping this step is the single most likely
   reason the panel times out.

## Turning it on

**Settings → Enable GitHub Copilot chat.** Then press **Test**. The check
connects to Copilot the same way the chat does, without asking it anything, so
it doesn't use up a premium request. It reports which command it ran, whether
a token is set, which folder Copilot works in, whether it may change notes,
what it connected to, the model, and how attachments will be sent.

A chat icon appears next to Search and Outline. The chat opens in the right
drawer, which you can widen by dragging its edge.

| Setting | What it does |
| --- | --- |
| **Copilot command** | Leave empty if `copilot` is on your `PATH`. Set the full path if a managed machine installs it somewhere else. |
| **Model** | The model to start with. You can also switch from the chat. |
| **Let Copilot create and change notes** | Needed for "file this away" requests. Off makes Copilot read-only. |

## Using it

Type a question and press **Enter** (Shift+Enter for a new line).

While Copilot works, each step shows as a card: one for its reasoning, and
one for each thing it does, such as searching the notes, reading a file or
editing a note. The cards stay open while it works and fold to one line each
when it finishes, so the answer is what you read. Click a card to open it
again. The **Ask** button becomes **Stop** while a question is running.

The notes an answer drew on appear under it as buttons. Clicking one opens
the note at the cited line.

**New conversation** (the pencil at the top of the chat) starts fresh.

### Attaching files

Click the paperclip, or drop files anywhere on the chat. Each file shows as a
chip above the text box until you send.

- **Text files** (`.md`, `.txt`, `.csv`, `.json` and the like) are sent as text.
- **Word, PowerPoint, Excel, OpenDocument, RTF, EPUB and HTML** are converted
  to Markdown with pandoc first, so Copilot reads the content rather than the
  file format. The chip says **→ Markdown** when that worked.
- **Images** are sent as images when your model can see them.
- **PDFs and anything else** are passed as files Copilot can open.

Attached files are copied into the app's own folder for the conversation and
removed when you start a new conversation or restart the app. The originals
are never touched.

### Choosing a model

The model menu sits in the text box. Its list comes from your Copilot CLI, so
it shows what your licence allows. If the CLI doesn't offer a list, the menu
shows the models in GitHub's documentation instead, and says so in its tooltip.

### Usage

The gauge at the top of the chat shows what Copilot reports for this
conversation: how many questions you've asked and how full its working memory
(context) is, plus a cost if Copilot reports one.

Your monthly premium-request allowance isn't available to other apps. GitHub
shows it only on your account, and the usage panel links there.

### Your own prompts and agents

The bolt button in the text box (or typing `/` in an empty box) opens your
own **prompts** and **agents**. Add and edit them under **Prompts and
agents…** in that menu, in the Notebook menu, or in Settings › GitHub
Copilot. A new one is in the chat the moment you save it.

- A **prompt** is a request you make often, such as *"add a TL;DR to the top
  of this note"*. Choosing it sends it straight away, or, if you set it to,
  puts it in the box so you can change it first. Prompts can use
  placeholders, filled in when they run:

  | Placeholder | Becomes |
  | --- | --- |
  | `{{note}}` | the open note's path, e.g. `Meetings/2026-11-28 Claims sync.md` |
  | `{{title}}` | the open note's title |
  | `{{section}}` | the open note's section |
  | `{{date}}` | today, as `YYYY-MM-DD` |
  | `{{weekday}}` | today's weekday |

  A prompt that uses `{{note}}` or `{{title}}` won't run without a note open,
  and any unsaved edits to the open note are saved first so Copilot reads
  what you see. When Copilot changes the open note, the new text appears in
  it as long as you have no unsaved edits of your own.

- An **agent** is a standing set of instructions, such as *"when I attach
  meeting overviews, file each one as a note in Meetings"*. Switch one on and
  it shows above the text box and goes with every question, attachments
  included, until you switch it off with its × or start a new conversation.
  Only one agent is on at a time.

The manager can add two examples to start from: a **TL;DR at the top** prompt
and a **Meeting importer** agent.

Each prompt and agent is a Markdown file in the notebook's `.flows` folder,
so it syncs and travels with the notebook like your templates do:

```markdown
---
name: TL;DR at the top
kind: prompt
description: Summarise the open note in a callout at its top
run: now
---
Read {{note}}. Add a TL;DR callout at the very top of its body …
```

Agents and prompts follow the same rules as anything you type: what Copilot
may touch is still set by the rules below, whatever the instructions say.

## What it can and cannot touch

Copilot works inside your notebook folder. Before each action it asks the
app's permission, and the app answers by these rules, without a dialog:

| Copilot wants to… | Answer |
| --- | --- |
| Read or search notes | Yes, inside the notebook and your attachments only |
| Read anything else on your computer | **No** |
| Create or change a note | Yes if **Let Copilot create and change notes** is on, and only inside the notebook |
| Run a command | Yes if changes are allowed, unless it's on the list below |
| Delete a file | **Never** |
| Fetch a web page | **Never** |

These commands are refused however they're written: `rm` · `rmdir` · `del` ·
`erase` · `Remove-Item` · `format` · `git push` · `git reset` · `git clean` ·
`curl` · `wget` · `Invoke-WebRequest`. The check errs on the side of refusing,
so a harmless command that mentions one of these words may be refused too.

A refused step shows as a red card with the reason, and stays open after the
answer so you can see why the answer may be incomplete.

## Privacy

This is the one AI feature in the app that sends your notes off the machine.
Answering a question means Copilot reads notes and attachments and sends
their contents to GitHub's service. The read rule above is what keeps the rest
of your computer out of that. The **Local AI** feature is the opposite trade:
it talks only to a model server on your own machine, but cannot search your
notebook for you. Both are off until you turn them on, and they are independent.

## Older Copilot CLIs

The step-by-step cards use Copilot's Agent Client Protocol mode (`copilot
--acp`), which GitHub calls a public preview. If your CLI doesn't support it,
the chat says so and carries on in basic mode: the answer arrives all at once,
without cards. Updating the CLI brings the cards back.

## When it doesn't work

Press **Test** in Settings first. It's faster than guessing, and free.

| What the check says | What to do |
| --- | --- |
| *"`copilot` was not found"* | Install the CLI, or put its full path in **Copilot command**. |
| *Copilot needs you to sign in* | Run `copilot` in a terminal and use `/login`, or set `GH_TOKEN`. |
| *Did not answer within…* | Run `copilot` once in your notebook folder and approve it, then test again. |
| *Live progress unavailable, using basic mode* | Your CLI predates ACP. Everything works; update the CLI for the cards. |
| An answer arrives without source links | Copilot answered without reading a note, or cited one that isn't there. Citations that don't lead to a real note inside the notebook are dropped rather than shown as dead links. |
