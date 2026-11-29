# Adroit CLI

The `adroit` command: every command a person or a session types, as a client of
an Adroit Server over [Adroit Link](https://github.com/adroit-app/adroit-link).

## How it is built

- **Test first.** Red → green → refactor. Write the failing test before the
  code that makes it pass.
- **Each layer holds one thing.** Put a fact in the one layer that owns it,
  and nowhere else.

  | Layer | Holds |
  | --- | --- |
  | `docs/concept.md` | what this is and for whom |
  | `docs/adr/` | one decision and why it was made |
  | `docs/spec/` | the behaviour users and other components can rely on |
  | Tests | the details that pin the behaviour down: rules, boundaries, tables |
  | Code | how it is done |
  | Commits | why a change was made |
  | Comments | why it is not done another way |

  Before writing, fixing or reviewing a record, read `docs/adr/README.md`;
  before writing, fixing or reviewing a spec, read `docs/spec/README.md`.
  Follow their writing order.
- **Dependencies are current.** Before adding or bumping one, look up its
  latest release in the registry. Do not copy a version from memory or from
  another repository.
- **The contract is adroit-link's.** What goes over a link, and the messages
  on its streams, are defined in `adroit-link`, pinned by revision in
  `Cargo.toml`. When the CLI needs something the contract does not say, raise
  it there rather than defining it here.

## Quality gate

Run `just ci` before reporting a change as done. CI runs the same recipe.

## Layout

| Path | What lives there |
| --- | --- |
| `src/main.rs` | the `adroit` command: which command was asked, and its exit code |
| `src/` | each command's client side, the environments it links to, the client's key, and the work host's conversation over a link |
| `tests/` | the commands run against an in-process server built on `adroit_link::Server` |
| `docs/` | concept, ADRs, specs |
| `scripts/` | what a release runs, and CI with it: stamping the version, packaging |

## Language

- README, docs and commit messages: English
- Code comments, log and error messages: English

## Commits

Scoped Commits:

```
<scope>: <description>

<why this change is needed>
```

- The scope names where the change is, from the table below. Several scopes
  are joined with `, `; a change across the whole tree uses `treewide`.
- The description starts in lower case, has no trailing period, and stays
  within 72 characters.
- The body explains why. The code shows how; the tests show what.
- A release commit is `release: vX.Y.Z`.
- A breaking change says so in the body and carries a `BREAKING CHANGE:`
  trailer.

| Scope | Covers |
| --- | --- |
| `cli` | `src/main.rs`, what is asked and how it is told |
| `session` | `adroit session …` |
| `terminal` | `adroit terminal …` |
| `drive` | `adroit drive …`, sessions driven through their agents' protocols on their session streams |
| `env` | `adroit env …`, environments, the client's key and linking to a server |
| `work` | the work host's conversation over a link |
| `tests` | `tests/` |
| `docs` | `docs/concept.md`, `README.md`, `AGENTS.md` |
| `adr` | `docs/adr/` |
| `spec` | `docs/spec/` |
| `ci` | `.github/` |
| `nix` | `flake.nix`, `flake.lock` |
| `tooling` | `justfile`, `scripts/`, `rust-toolchain.toml`, `Cargo.toml`, `.envrc.sample`, `.gitattributes`, `.claude/` |
| `deps` | dependency updates |

Add a row when a new area appears.
