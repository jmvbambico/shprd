# Program icons

The one source of the logos both apps draw for a program (harness): the web
app imports these files, and the Herdr desktop gets them through
`host/herdr-desktop/bin/sync-shared` (copied into `mods/shprd-tabs/icons/program/`,
used when Herdr's own list of agents has no icon for a program).

- `claude`, `codex`, `opencode`, `pi`: the agent icons Herdr itself ships (LobeHub icons, MIT, and the
  agents' own marks); `pi` is drawn in the current colour.
- `kilo`: the Kilo Code mark (MIT), as the desktop already carried it.
- `antigravity`: shprd's drawn mark.

Trademarks belong to their owners. A program with no file here is drawn as a neutral dot.
