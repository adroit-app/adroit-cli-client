# Adroit CLI

The `adroit` command: every command a person, a script or an agent's session
types to work with an [Adroit Server](https://github.com/adroit-app/adroit-server),
as its client over [Adroit Link](https://github.com/adroit-app/adroit-link). It
installs no server, so a laptop that drives servers elsewhere needs only this.

```sh
# The server on this machine is used unless another environment is named.
adroit session start --agent codex --dir ~/src/api -- "find why the login test is flaky"
adroit session list
adroit terminal start --program command -- make test

# Pair once with a server on another machine: type the code it shows there,
# with `adroit-server remote pair`.
adroit env pair work-mac.tailnet --name work
adroit --env work session list
adroit --env work session wait api --timeout 600

# `ADROIT_ENV` names the environment for every command in a shell.
ADROIT_ENV=work adroit terminal list
adroit env list
adroit env forget work
```

A session runs its agent through the agent's own protocol, and is named by
its id, its code, or a name no other session has:

```sh
adroit session start --agent claude --dir ~/src/api --name api --permission-mode acceptEdits -- "fix the flaky test"
adroit session list                     # id, code, agent, idle/working/waiting/stopped, last event, folder, name
adroit session show api --turns 2       # how it stands, and what its last turns said
adroit session wait api --timeout 600   # until its turn ends or it asks something; exits 3 if it still works
adroit session send api --follow-up --image shot.png -- "and the page in the screenshot"
adroit session events api --from 1      # what it logged; --follow for what comes next, --json for one event per line
adroit session answer api a1 choose 1   # allow [--always], deny [--reason …], text …
adroit session watch                    # each session as JSON, as listed and as it changes; {"id":…,"removed":true} once forgotten
adroit session changes api              # the files its tools changed
adroit session interrupt api
adroit session tui api                  # the command that opens it in its agent's own TUI
adroit session end api
adroit session resume api -- "go on"    # its agent again, on its conversation
adroit session forget api               # once ended: listed no longer, its log gone
adroit session start --profile claude-work --permissions read_only --scratch -- "try the idea"
adroit session rename k7f3 scratch-idea # named by its code, as `list` shows it
```

From inside a session, `adroit session start` asks that session's server to
open the new one beside it, and also takes `--worktree` and `--background`.

A command that changes something is asked under an ID. One whose answer was
lost exits with status 6 and is never asked again: check what came of it
instead.

## Development

Enter the development shell with `nix develop` (or copy `.envrc.sample` to
`.envrc` and `direnv allow`), then:

```sh
just fmt   # format every source
just ci    # everything CI runs: format check, lint, tests
```

The design lives in [docs/concept.md](docs/concept.md), the decisions behind it
in [docs/adr/](docs/adr/), and the behaviour it promises in
[docs/spec/](docs/spec/).

## License

MIT. See [LICENSE](LICENSE).
