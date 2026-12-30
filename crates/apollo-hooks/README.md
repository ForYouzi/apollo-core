# apollo-hooks

How Apollo TUI and the Apollo app run the hooks of plugins. A plugin of the TUI and a mod of the app
name their hooks in the same way, in `apollo-plugin.toml`. The contract in words is the Wiki page
`Hooks`.

A script runs the hooks, on the computer that the plugins are on: `src/hooks.sh`, and `src/hooks.ps1` on
Windows. It runs in a terminal of core that no client shows. That computer needs nothing but
`apollo-core`. So a hook runs with a window and without one, and once, however many clients there are.

- `manifest` reads the part of `apollo-plugin.toml` that names hooks.
- `Table` is the hooks of one client. Each client has its own, and only that changes it.
- `Hooks::is_set` looks at the terminal of the script and says whether all is as it should be. It asks
  nothing, so a client can call it at every connect and when that terminal changes.
- `Hooks::set` makes it so. `look`, `plan` and `carry_out` are its parts: `plan` calls nobody and gives
  steps.
- `Hooks::note` tells hooks what a client did, `happened`, `moved` and `forget` what became of
  its change of the layout, and `show` how an agent is called.
- `Hooks::hooks` and `Hooks::runs` are what there is and what ran, as data. A client prints it.
- `Hooks::start` runs a command that a person starts, and it stands in the same list.
- `Hooks::manifests` reads the manifests on that computer. A client installs plugins by itself.

It draws nothing, logs nothing and has no connection of its own: a client gives it `Core`, one call
that waits for its answer. It can wait for seconds, so a client calls it away from the thread that
draws.

## Tests

`cargo test` runs the script of this system with a stand-in for core, and compares the files in
`examples`. With `UPDATE_EXAMPLES=1` it writes them again: read the difference before you commit it.
`APOLLO_TEST_SHELL=/bin/dash` runs the script with that shell.

`APOLLO_TEST_CORE=<folder with apollo-core> cargo test --test core` runs hooks in a real core,
and `--test windows` does it on Windows.

After a release every change of a script needs a new `VERSION` in both and in `src/jobs.rs`: clients of
several versions use one computer.

The program `apollo-core` does not use it, and it uses nothing of the program. Both clients take it from
this repository, at the commit of the core they are built for. Parts come from herdr: see `NOTICE`.
