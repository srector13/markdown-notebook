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
reports, in order: which command it will run, whether a token is set, which
folder it will run in, whether it may change notes, and — the row that actually
matters — whether a trivial question came back with an answer.

A chat bubble icon appears in the toolbar next to Search and Outline. The panel
shares the right drawer with them, so it is resizable by dragging its edge.

| Setting | What it does |
| --- | --- |
| **Copilot command** | Leave empty if `copilot` is on your `PATH`. Set the full path if a managed machine installs it somewhere else. |
| **Model** | Passed as `--model`. Empty uses the CLI's default. |
| **Let Copilot create and change notes** | Needed for "file this away" requests. Turn it off to keep the chat read-only. |

## Using it

Type a question and press **Enter** (Shift+Enter for a new line). Answers are
rendered as Markdown, and the notes an answer drew on appear underneath as
buttons — clicking one opens that note at the cited line.

The conversation is replayed to the agent on each question, so follow-ups like
*"and what did we decide?"* work. **Clear** starts a fresh thread; a long thread
is trimmed from the oldest end, because the whole prompt has to fit on a
command line.

## What it can and cannot touch

The agent runs with your notebook folder as its working directory, so that is
what it can see. On top of that, these are blocked on every request, and a
block beats any permission:

`rm` · `rmdir` · `del` · `erase` · `Remove-Item` · `format` · `git push` ·
`git reset` · `git clean` · `curl` · `wget` · `Invoke-WebRequest`

Turning off *"Let Copilot create and change notes"* removes file-writing
entirely, leaving a read-only assistant.

## Privacy

This is the one AI feature in the app that sends your notes off the machine.
Answering a question means the agent reads notes and sends their contents to
GitHub's service. The **Local AI** feature is the opposite trade: it talks only
to a model server on your own machine, but cannot search your notebook for you.
Both are off until you turn them on, and they are independent.

## When it doesn't work

Press **Test** in Settings first — it is faster than guessing.

| What the check says | What to do |
| --- | --- |
| *"`copilot` was not found"* | Install the CLI, or put its full path in **Copilot command**. |
| *Timed out* | Almost always the folder-trust prompt. Run `copilot` once in your notebook folder, approve it, then test again. |
| *Exited with…* and a sign-in message | Run `copilot` in a terminal and `/login`, or set `GH_TOKEN`. |
| *Answered, but with nothing in it* | The CLI ran but printed nothing usable. Check `copilot -p "say hi"` in a terminal. |
| An answer arrives, but with no source links | The agent answered without reading a note, or cited a path that is not there — citations that don't resolve to a real note inside the notebook are dropped rather than shown as dead links. |
