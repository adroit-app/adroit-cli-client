# Adroit CLI

The `adroit` command: every command a person, a script or an agent's session
types to work with an [Adroit Server](https://github.com/adroit-app/adroit-server),
as its client over [Adroit Link](https://github.com/adroit-app/adroit-link). It
installs no server, so a laptop that drives servers elsewhere needs only this.

```sh
# The server on this machine is used unless another environment is named.
adroit session start --dir ~/src/api -- "find why the login test is flaky"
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

A session can also be driven through its agent's own protocol, event by event:

```sh
id=$(adroit drive start --agent codex --dir ~/src/api --model gpt-5.5 --name api)
# --permission-mode acceptEdits starts Claude Code in its own mode; other agents refuse one
adroit drive list                       # id, agent, idle/working/waiting/stopped, last event, folder, name
adroit drive send "$id" -- "find why the login test is flaky"
adroit drive events "$id" --from 1      # what it logged; --follow for what comes next, --json for one event per line
adroit drive answer "$id" a1 choose 1   # allow [--always], deny, text …
adroit drive interrupt "$id"
adroit drive tui "$id"                  # the command that opens it in Codex's own TUI
adroit drive stop "$id"
```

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
