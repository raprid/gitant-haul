<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="haul/assets/brand/gitant-haul-dark.png">
    <img src="haul/assets/brand/gitant-haul-light.png" alt="Gitant Haul" width="160">
  </picture>
</p>

# gitant

A tiny git hosting service for one person on one machine. It listens on
`localhost` only and keeps to the essentials: repositories, issues and reviews.

- **Small.** One binary for the server and its command line, idling at about 6 MB of memory. The agents run elsewhere: in workers that connect to the server, usually from a Docker container.
- **Groups and subgroups.** Organise repositories in nested groups.
- **Issues and reviews.** Conversations are thread-based: every top-level
  comment starts a thread that can be replied to and resolved, and review
  threads can point at a line of the diff.
- **Upstreams.** Import a repository from GitHub (or any ssh or https URL),
  keep fetching from it, and review its branches locally.
- **AI agents in threads.** Mention `@claude` or `@codex` in a thread to have
  Claude Code or Codex read the code and answer there. They cannot change files.
- **Diagrams in Markdown.** `mermaid` and `plantuml` code blocks are drawn as
  diagrams, in comments, descriptions and files.
- **A command line.** `gitant` does from the terminal what the pages do.
- **Nothing else.** No CI, wiki, webhooks, forks or user management.

## Install

Requires `git` 2.38 or newer on the `PATH`, and a Rust toolchain to build.

```sh
cargo install --path haul                 # gitant: the server and its command line
gitant serve
```

Then open <http://localhost:7300>. Stop the server with Ctrl-C.

`gitant` alone is a complete git host. To have AI agents answer in threads,
add a worker (see [Workers](#workers)): a separate program, `gitant-worker`,
that connects to the server and runs the agents.

### Start at login (macOS)

```sh
gitant service install     # register with launchd and start now
gitant service status
gitant service uninstall   # stop and unregister; data is kept
```

`install` registers the binary you ran it with, so run it again after moving
the binary. Output goes to `~/.gitant/gitant.log`.

## Using it

1. Create a group on the start page, then a repository inside it. Groups can
   hold subgroups to any depth.
2. Push to the URL shown on the empty repository page:

   ```sh
   git remote add origin http://localhost:7300/acme/tools/cli.git
   git push -u origin main
   ```

3. Browse files, commits and branches under **Code**, **Commits** and
   **Branches**. Branches are grouped by their first path segment (`feat/`,
   `fix/`, …) in sections that fold.
4. Open issues under **Issues**. A new issue is given a purpose,
   **Investigation** or **Requirements**, shown as a tag and used to narrow
   the list. Each top-level comment starts a thread;
   reply inside it and resolve it when it is settled. An image can be put in
   any comment or description: paste it, drop it on the text box, or use
   **Attach image** (PNG, JPEG, GIF or WebP, up to 10 MB each). Pressing Enter in
   a list item (`-`, `*`, `1.`) starts the next one. Cmd+Enter (Ctrl+Enter
   elsewhere) sends the comment. **Edit** on an issue or a review opens the
   form in place, without leaving the page.
5. Push a branch and open a review from **Reviews** or from the branch list.
   Read it commit by commit (below); in a commit's diff, the comment icon
   next to a line starts a thread on that line. Merge
   with a merge commit, a squash, or a fast-forward.
6. The search box in the header finds groups, repositories, issues and
   reviews. Every word has to match; issues and reviews are matched on their
   title, description and comments.

Issues are numbered `#1`, `#2`, … and reviews `!1`, `!2`, … per repository.
Closed issues and closed or merged reviews take no more comments; reopen one to
continue.

**Comments.** The `⋮` menu of a comment copies a link to it, opens it as a
page to save as a PDF, edits it or deletes it. A file path in a diff has a
button that copies it.

**Diagrams.** A fenced code block marked `mermaid`, `plantuml` or `puml` is
replaced by the diagram, with its source folded under it; when it cannot be
drawn, the code stays and the reason is shown. mermaid is drawn in the browser
by a script built into the binary. PlantUML is drawn by the `plantuml` command
of the computer gitant runs on (set `GITANT_PLANTUML` if it is not on the
`PATH`), with its sandbox profile, so a diagram cannot read files or URLs.
Without JavaScript the code is shown as it is.

## Upstreams

A repository can follow one hosted elsewhere.

```sh
gitant repo import git@github.com:owner/name.git acme/tools/cli
```

The **New repository** form has the same option (**Import from**). An existing
repository gets an upstream in its **Settings**, or with
`gitant repo edit --upstream <url>`.

gitant treats the upstream the way a clone treats its remote:

- **Fetch** (the button on the repository and branches pages, or
  `gitant repo sync`) copies the upstream's branches to `origin/<name>` and
  its new tags. `origin/` always mirrors the upstream, including deletions.
- Local branches are the ones in gitant itself. A fetch never creates one; it
  only fast-forwards a local branch that is behind its `origin/` namesake.
  Branches with commits of their own are left alone.
- The **Branches** page shows both under **local** and **origin** tabs, says how
  far each local branch is ahead of or behind origin, and can create a local
  branch from an origin one. **Pull** on a local branch fetches that one branch
  from the upstream and fast-forwards the local branch to it; a branch with
  commits of its own is left as it is, since gitant never merges here.
- Importing creates one local branch, the upstream's default.

The upstream is reached with your own ssh keys or credential helper. gitant
cannot answer prompts, so a key that needs a passphrase must already be in the
agent. Only `ssh` and `https` URLs are accepted.

### Reviewing upstream branches

A review can have `origin/<name>` as its source, its target, or both, to read
and discuss work that lives on the upstream. Such a review is **review only**:
it is merged on the upstream, not here. After a fetch, a review whose commits
have all arrived in its target is marked as merged. (A squash or rebase merge
on the upstream leaves no such trace; close those reviews by hand.) If the
upstream deletes the branch, the review keeps showing what was last seen.

To start from a GitHub pull request, give its address (or just its number) in
the **New review** form, or run `gitant review import <address>`. gitant reads
the title, description and branches with the `gh` command you are logged in
with, fetches the upstream, and creates the review. Nothing else is copied, and
nothing is written to GitHub. Pull requests from forks are not supported yet.

## Command line

The other `gitant` commands talk to the running server. Inside a clone of a
gitant repository they find the repository themselves; elsewhere pass
`-R <group>/<repo>`.

```sh
gitant status                          # is the server up, and what is open
gitant repo list
gitant repo create acme/tools/cli --clone
gitant issue create -t "Crash on empty input" --purpose investigation
gitant review create -t "Fix the crash"   # from the current branch
gitant review view 3
gitant review diff 3
gitant review merge 3 --squash
gitant thread reply 12 -b "Done in the last push."
gitant search crash
gitant browse                          # open the repository in the browser
```

| Command | What it covers |
|---|---|
| `group`, `repo` | list, view, create, edit, delete; `repo clone`, `import`, `sync` |
| `issue` | list, view, create, edit, close, reopen, comment |
| `review` (alias `pr`) | the same, plus `diff`, `merge` and `checkout` |
| `thread` | list, view, reply, resolve, unresolve, delete, delete-comment |
| `user` | accounts for other authors, such as AI agents |
| `agent`, `worker` | the agent jobs, and the workers that run them |
| `uploads` | `sweep`: remove attached images nothing refers to |
| `config` | read and change `config.toml` |
| `api` | call the JSON API directly |
| `completion` | shell completion script (`gitant completion zsh`) |

Lists print tab-separated when piped, and most commands take `--json`.

### JSON API

Everything the pages show comes from the same data as the JSON API, under
`/-/api/v1/` for the whole server and `/<path>/-/api/v1/` for one group or
repository:

```sh
gitant api repos
gitant api '/acme/tools/cli/-/api/v1/reviews?state=open'
curl http://localhost:7300/acme/tools/cli/-/api/v1/issues/1
```

Writes need `Content-Type: application/json`.

## AI agents

Mention an agent in a thread and it answers in that thread. The agent's own
command line tool does the work ([Claude Code] and/or [Codex]), on a
[worker](#workers) that is registered with this gitant and logged in to them.

```sh
gitant user create claude --kind ai --display-name Claude
gitant user create codex --kind ai --display-name Codex
gitant worker add docker-1  # prints the token to start a worker with
```

**Asking.** Write `@claude …` or `@codex …` in a comment: everything you write
is the question, and the only choice is whom to ask. The agent reads the code
and answers; it cannot change files. On an issue it reads the issue's branch,
on a review the review's branch. A mention inside a code block, inline code or
a quote is not a request.

An agent is given the title and description, and the thread it is asked in.
On an issue, the comment field has two boxes under it. **Give the agent all
threads of this issue**: an agent mentioned in that comment is also given every
other thread, to answer about the discussion as a whole. **Let the agent read
all branches**: it may read the other branches of the repository too, not only
the issue's; the worker brings the worktrees of those branches up to date and
opens them to it. Without it, the other worktrees are closed to the agent (to
Claude Code by its settings; Codex is only told so). From the command line,
these are `--all-threads` and `--all-branches`. Nothing written after the name
is read as an option. In
the thread of a commit (see below) the agent is told which commit the thread is
about, and in a thread on a line, which lines. When an issue has a purpose, the request starts
with a sentence that says so.

**No commands.** Nothing after the name is read as a command: `@claude fix …`
is a question that starts with "fix". Agents have no way to change the code;
that is done by you, in your own clone.

**Where a repository is on this computer.** The **Clone** menu of the Code tab
also gives the path on disk of the bare repository that gitant serves, with a
copy button, so you can open a terminal there and use git directly (its
branches are `refs/heads/*`, the fetched upstream `refs/remotes/origin/*`).
The agents work in clones of their own, inside their worker.

**Saving an answer as a PDF.** A comment written by an agent has a **PDF**
link in its `⋮` menu. It opens that text alone on a
page laid out for paper, always in the light colours, and brings up the
browser's print dialog once its images and diagrams are there: choose *Save as
PDF*. Nothing is installed or generated on the server for this.

**Images.** Agents see the images attached to what they are given: the
description, the comments of the thread, and when all threads are given, every
thread of the issue. For each request, the images the text
refers to (the newest 20) are copied to a directory of that run, and the prompt
lists where each is. With the default commands, Claude Code is given that
directory to read (`--add-dir`) and Codex gets the images attached to the
prompt (`-i`); a command of your own gets the paths in the prompt only. The
copies are removed when the agent is done.

**Issues of a group.** A group has issues of its own (**Issues** in the group's
menu), for work that spans several of its repositories. When you create or edit
one, every repository under the group, subgroups included, gets a row: choose
the branch the issue is about there, or **Not included**. Such an issue is
numbered within the group, shows the chosen repositories and branches under its
title, and is also listed, marked **group issue**, among the issues of each
repository it includes. Threads, PDF and deleting work as on any
issue. A question there is given every included repository at its chosen
branch: the agent works in the first one, and the prompt lists where the others
are checked out. The command line and the JSON API do not cover issues of
groups yet.

**Deleting an issue.** **Delete** on an issue removes it for good, with its
threads and comments and the requests to agents;
reviews opened from it stay. The dialog asks you to type `approve` before its
button can be pressed, and the server checks the word too. An issue cannot be
deleted while an agent is still working on one of its requests. The number of
a deleted issue is not kept: the next issue gets the highest number plus one.

**Issues and branches.** An issue can name the branch it is about when it is
created or edited (`gitant issue create --branch feat/x`, `gitant issue edit 3
--branch ""` to go back to the default). The issue is always set to a local
branch: choosing a branch of the upstream (`origin/<name>`) sets it to the
local branch `<name>`, created from the upstream branch if it does not exist
yet (what `git checkout <name>` does in a clone). The issue shows a mark when
that local branch is not at the same commit as `origin/<name>`.
Questions on that issue are then answered from that branch's worktree,
the same one its reviews use, instead of from the default branch. If the branch
is deleted later, the request fails with a message rather than quietly reading
another branch.

**Models.** The model is chosen for each worker, not in the comment: a
worker's page under Settings → Workers has **Models**, with a family for Claude
(`sonnet`, `opus`, `fable`, `haiku`) and one for Codex (`luna`, `sol`, `astra`,
`terra`). Without a choice Claude uses `sonnet` and Codex `luna`. The newest
model of the family is used, with `high` effort. Codex has no name for "the
newest", so the worker reads it from the model list Codex keeps in
`~/.codex/models_cache.json`. The choice is sent with each job (questions,
proposals of setup scripts) and holds from the next request on.

**Reading a review commit by commit.** The **Commits** tab lists the commits
of a review in reading order, each with how far you are with it: not reviewed,
reviewing, or reviewed. A row opens its commit wherever you click it. A commit
opens as a diff, with the tag beside its subject to set that state, and buttons
to the commit before and after. Threads can be started on its lines, on one
line or on a range (drag over the comment icons, or shift-click a second one).
A line thread belongs to the review, not to the commit: it shows up in every
commit whose diff has that line, and its place in the Conversation links to the
commit that changes the line. Below the changes there is one thread for the
commit itself, for questions about it or notes on it; it is listed in the
Conversation too. The Commits tab shows the tally, and the tab itself counts
the reviewed ones (`5/18`). The state is kept for a commit as it is: after a
rebase, the commits that were rewritten start as not reviewed again. The
**Changes** tab, the whole diff on one page, is hidden unless it is turned on
in Settings, since it uses more memory.

**Where agents work.** A worker clones the repositories it is given from the
server, into its volume (`/home/worker/.gitant-worker/workspaces/<path>/`),
laid out like the groups. A branch that is read gets a worktree of its own
there, `.worktrees/<branch>/` (a branch `feat/x` is in `.worktrees/feat/x/`):
questions are answered from it, and it is
the folder **Open in VS Code** and **Open a terminal** open.

**What agents may do.** Questions run read-only: the agent gets
no tool for editing files, and what it changed through a command is undone
afterwards. Which tools Claude Code gets is set in
`.gitant-worker/agents/claude/` in the volume. Commands are not held back
further: the tools' own sandboxes do not work inside a container, so they are
off, and the container is the boundary. The agent sees the clones and the
logins of that worker, and nothing of your computer. Both agents may search
the web.

Towards the server, a job can do very little: its token lets it clone the
repositories of that job, never push, and stops working when the job ends.

**Length of answers.** The agent is told to follow the length a request asks
for, and otherwise to stay within `max_output_tokens` (600). An answer longer
than `cut_output_tokens` (four times that) is cut there.

**Jobs.** The server queues the requests and hands each one to the worker of
its repository; gitant can be used without any worker (requests then wait).
Questions run side by side, up to the number of jobs the worker takes at a
time. `gitant agent jobs` lists them with their state, `gitant agent retry
<id>` queues one again (as does the round arrow next to a request that ended in
error, in its thread), and a job that fails says why in the thread. A job that
waits because its worker is not connected says so too.

Each agent can be tuned in `config.toml`:

```toml
[agents.claude]
timeout_secs = 600
max_output_tokens = 600
cut_output_tokens = 2400
# command, ask_command: the program and arguments to run on the worker, as a
# list. The prompt arrives on stdin.
```

This is the server's `config.toml`: the worker is told how to run each job,
and has no configuration of its own besides its address and token.

Any account of kind `ai` with a `command` works the same way, so other tools
can be wired in.

[Claude Code]: https://claude.com/claude-code
[Codex]: https://github.com/openai/codex

## Workers

A worker is `gitant-worker`: it asks the server for work, runs the agents, and
returns the results. It needs nothing from the server's machine but the HTTP
port: no shared disk, no database. The connection always starts from the
worker, so nothing has to be opened on its side.

**Register.** **Settings → Workers → New worker** (or `gitant worker add
<name>`) creates the worker and shows its token, once. Start the worker with
that token.

A worker runs in a Docker container. The agents see only that container: the
clones and the logins of that worker, and nothing of your computer.

```sh
docker build -f worker/Dockerfile -t gitant-worker .
docker run -d --name gitant-worker --restart unless-stopped \
  -e GITANT_URL=http://host.docker.internal:7300 \
  -e GITANT_WORKER_TOKEN=gtw_... \
  -v gitant-worker-home:/home/worker \
  gitant-worker
```

The image holds `gitant-worker`, git, the GitHub CLI, Claude Code and Codex,
and no toolchains: what a repository needs is installed by its setup script
(below). The volume keeps the logins and the clones; keep the same volume when
you replace the container with a newer image. The tools' own sandboxes are off
in the container (they do not work there), and the container is the boundary.
`GITANT_WORKER_JOBS` sets how many jobs a worker runs at a time (2).

With Docker Desktop or Colima on macOS, `host.docker.internal` reaches a
server that listens on `127.0.0.1`. On Linux it does not: start the server
with `gitant serve --bind <address of the Docker bridge>` (or `bind` in
`config.toml`) and give the container that address. Whatever the address,
a request that does not come from this computer is let in only with a worker's
token, and only to what workers use.

**Log in from the page.** A worker's page under Settings → Workers shows
whether Claude Code, Codex and the GitHub CLI are installed and logged in
there, and has **Log in** for each. Pressing it runs the tool's own login
command on the worker; the page then gives the address to open in your browser
and, for Codex and GitHub, the code to enter there (Claude Code may show a code
on its page instead, to paste back). The login is stored by the tool, on the
worker. gitant passes the address and the code along and keeps neither.
**Log out**, **Cancel** and **Check again** work the same way.

**A shell in the container.** A connected worker's page has **Open a
terminal**: a `docker exec -it … bash` command that starts a shell in its
container, as the user the agents run as, who may `sudo`. Use it to install
something by hand. What goes under the home directory stays on the volume;
system packages are gone with the container, so put those in a setup script.

**The environment of a repository.** A container starts without compilers or
language runtimes. In a repository's settings, **Environment** holds a setup
script that installs what the agents need to build and test it. **Ask Claude**
(or Codex) has an agent read the repository and propose one, with a note on
what it installs and why; nothing runs yet. You read the script, change what
you like, and **Approve and run**: it then runs in the worker's container, in a
checkout of the repository, with `bash`, as a user who may `sudo`, and its
output and exit code come back to the page. The approved script stays with the
repository. A container that has not run it (a new one, after the image was
updated) runs it again before its first request for that repository; what was
installed under the home directory is still there then, system packages are
not.

**One worker per repository.** Every repository is handled by exactly one
worker: the one chosen in its settings, else the one chosen by the nearest
group above it, else the default worker (the first one added, until you change
it). The issues of a group go to the group's worker. If that worker is not
connected, the requests wait for it; they are not given to another. A worker
that a repository or group has chosen, and the default worker, can only be
removed by naming the one that takes its place.

```sh
gitant worker list
gitant worker add <name>            # prints the token
gitant worker default <name>
gitant worker token <name>          # a new token; the old one stops working
gitant worker remove <name> [--replace-with <other>]
```

When a worker stops or loses its connection, the jobs it was running end in
error (ask again, or use the round arrow). The server can be restarted while
agents work: the worker keeps going and returns its results when the server is
back.

### Reading a review in VS Code, or in a terminal

A review has a blue **Open in VS Code** button at the top right, on every tab.
It shows a `code --folder-uri …` command. Run it in a terminal, and VS Code opens the branch of the review inside the
worker's container, with the Dev Containers extension. The `▾` beside the
button also offers **Open a terminal**: a `docker exec -it -w … bash` command
that starts a shell in the same folder of the container. gitant only shows the
commands; it does not run them.

The worker checks the branch out when the review is created, into the worktree
agents read, so it is for reading. **Prepare worktree** does it again: it
creates the worktree if the worker does not have it (a new container, another
worker) and brings in new commits if it does.

The VS Code command names the Docker context in use (`docker context show`), since the
extension otherwise looks in the `default` one and does not find a container of
Colima or the like. This works when the worker's container runs on the Docker
of the computer you sit at. A worker started with a host name of its own says
which container it is in with `GITANT_WORKER_CONTAINER`.

## Settings page

**Settings** opens two entries under it in the sidebar (the arrow beside it shows or hides them). **General** shows how this
gitant is set up, whether the Changes tab of reviews is shown (off by default: reviews are read commit by commit), and the state of
the `gh` command on this computer (the server uses it to read a pull request
when a review is created from one): whether it is logged in, with which
accounts and which one is active, and which repositories follow GitHub.
**Workers** lists the workers and leads to each one's page, where the logins
and the models of that worker are set (see [Workers](#workers)). The same data is at `gitant api settings`.

## Data

Everything lives in the data directory:

```
~/.gitant/
├── config.toml      optional settings
├── gitant.db        groups, issues, reviews, comments, agent jobs (SQLite)
├── gitant.log       server output when started by launchd
├── repos/           bare repositories, laid out like the URLs
│   └── acme/tools/cli.git
└── uploads/         images attached to comments
```

To back up, stop the server and copy the directory. The repositories are
ordinary bare git repositories and can be cloned straight from disk.
The `workspaces/` and `hooks/` directories left by an older version are no
longer used and can be removed. The volume of a worker's
container holds its clones, the agents' settings and their logins; only the
logins cannot be recreated.

## Memory

The release build on macOS (Apple silicon) uses about 6 MB of resident memory
once it has served its first page, and stays around there.

gitant stays small because it does very little itself: pages are rendered on
the server (the one small script only adds conveniences such as Markdown preview,
attaching images and drawing diagrams, and everything else works without it), git work is done by short-lived `git`
processes, clones and pushes are streamed rather than buffered, and the
SQLite page cache is capped at 2 MB. Agents run in separate processes that end
with their job. Files larger than 512 KB are not rendered, and in a diff a file
whose changes exceed 256 KB is listed without its content.

## Security model

gitant has no accounts or passwords. It binds to `127.0.0.1`, rejects requests whose
`Host` is not a loopback name, and rejects cross-site writes, so that other
machines and web pages you visit cannot reach it. Do not expose it through a
reverse proxy or a tunnel.

Workers are the exception, and they carry tokens. A worker's token opens the
worker routes only; a job's token opens the clone of that job's repositories,
for as long as the job runs. Only hashes of the tokens
are stored. Such a request is accepted from a name that is not loopback (a
container reaching the host), and, when the server listens on another address
(`--bind`), from another machine: without a token, nothing is. The traffic is
plain HTTP, so keep workers on the same machine or a network you trust.

Markdown is rendered without raw HTML, and files served from repositories are
sent as plain text or images only, so repository content cannot run scripts in
the gitant origin.

Pages carry a content security policy: scripts come from gitant alone, and
images from gitant or `data:` URLs.

Agents are different: they run programs in their worker's container on the
strength of a comment, within the limits described under
[AI agents](#ai-agents). Since only
you can write comments, only you can start one — but an agent reads the
repository it works in, so point agents only at code you trust.

## Limits

- Reviews are between branches of the same repository (its own or its
  upstream's). Reviews that involve an upstream branch cannot be merged here.
- Nothing is pushed to the upstream; do that from your own clone.
- Reviews cannot be deleted (issues can), and groups and repositories cannot be
  renamed or moved. Comments can be deleted (**Delete** in the comment's menu, or
  `gitant thread delete` / `delete-comment`): it asks twice, and deleting the
  first comment of a thread deletes the whole thread.
- An image that no comment or description refers to any more is removed the next
  time the server starts, once it is a day old (`gitant uploads sweep` does
  the same on request; `--dry-run` only lists them, `--all` skips the day).
- No syntax highlighting, blame or per-file history.
- Search does not look inside repository files; use `git grep` in a clone.
- Pages do not refresh by themselves: reload to see an agent's answer.
- Agents only answer questions: nothing in gitant has an agent change code.

## Development

```sh
cargo test --workspace
cargo run -p gitant -- --data-dir /tmp/gitant-dev serve --port 7301
cargo run -p gitant -- --data-dir /tmp/gitant-dev worker add dev      # prints a token
GITANT_URL=http://localhost:7301 GITANT_WORKER_TOKEN=... \
  cargo run -p gitant-worker -- --home /tmp/gitant-dev-worker serve
```

Started like this, outside a container, the worker is for development only: it
runs the agents with the logins of your account, inside the tools' own
sandboxes, and refuses to run setup scripts. The image turns both the other
way (`GITANT_WORKER_SANDBOX=off`, `GITANT_WORKER_SETUP=allow`).

The code is a Cargo workspace of three crates.

- `haul/` (`gitant`): the server and the command line. `src/web/` holds the
  HTTP layer (pages and the JSON API share `src/web/data.rs`; the worker API is
  `src/web/worker_api.rs`), `src/cli/` the command line, `templates/` the HTML
  and `assets/` what the pages load. The other files of `src/` are storage and
  rules, and know nothing about HTTP, HTML or command lines: the database and
  its migrations, groups and repositories, issues, reviews, threads, git and
  diffs, upstreams, the configuration, and the agent jobs: the queue, the
  prompts (`prompts.rs`), the workers and which repository each handles
  (`workers.rs`), and handing a job over and saving its result (`dispatch.rs`).
- `worker/` (`gitant-worker`): `serve.rs` asks for work, `job.rs` runs a job in
  a process of its own, `checkout.rs` keeps the clones, `login.rs` and
  `status.rs` look after the agents' command line tools.
- `protocol/` (`gitant-protocol`): the JSON of the worker API
  (`/-/worker/v1/`), which is all the server and the worker share. Both depend
  on it.

A worker may be older than the server it talks to, so change the protocol by
adding fields; raise `API_VERSION` when that is not enough. Schema changes are
appended as new files in `haul/migrations/` and to `MIGRATIONS` in
`haul/src/db.rs`; only the server opens the database.

## Contributing

This is a personal project. The issues here are the owner's own notes: issues
and pull requests from others are not accepted, and an issue opened by someone
else is closed automatically. You are welcome to fork it.

## License

[MIT](LICENSE). The bundled copy of [Mermaid](https://github.com/mermaid-js/mermaid)
in `haul/assets/vendor/` is under its own MIT license.
