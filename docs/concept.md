# Concept

This document describes what Adroit CLI is for and the ideas every design
decision rests on. It is rewritten in place as the concept evolves; decisions
built on it are recorded as ADRs.

## What it is

The `adroit` command: every command a person, a script or an agent's session
types to work with an Adroit Server — starting and steering sessions, opening
and driving terminals beside them — as a client of that server over Adroit
Link. It runs on the server's machine or on any other.

## Who it is for

- A person at a terminal, on the server's machine or on a laptop that drives
  servers elsewhere.
- Scripts and programs outside Adroit that start sessions or watch them.
- The sessions an Adroit Server runs, which type `adroit terminal start`,
  `adroit session start` and the like.

## Principles

- **A client and nothing more.** Installing the CLI installs no server.
  Whatever the server holds — the work, the sessions, the terminals, the
  settings — the CLI asks for; it keeps only its own key and the servers it
  knows.
- **Every command names an environment.** An environment is one server the
  CLI links to, by name. The local server is the one used when none is named,
  and any other is named with `--env`.
- **Local and remote are the same command.** A command works the same against
  the server on this machine and one across the world; only the first link to
  a remote server needs pairing.
- **A change is asked once.** A command that changes something is sent under
  an ID, and one whose answer was lost is reported as unknown, never sent
  again.

## What it does not do

- Serve anything. The server's own commands — the MCP server agents start,
  registering the server as a service, approving pairings — come with Adroit
  Server.
- Draw a window. Adroit Desktop does that, and bundles this CLI.
- Reach a server outside its network. Tailscale and the like do that.
