# apollo-layout

The layout that Apollo TUI and the Apollo app share in apollo-core: its format, what an action
makes of it, and how it is repaired after a crash. It draws nothing, waits for nothing and calls
nothing. The contract in words is the Wiki page `Layout`.

- `Layout::read` reads the document `apollo.layout` and keeps every field it does not know.
- `Layout::apply` applies an `Intent`, and says which programs end after the write.
- `repair` brings the document and the living programs together.
- `examples` has one file for each rule. Both clients run them.

The program `apollo-core` does not use it, and it uses nothing of the program. Both clients take it from
this repository, at the commit of the core they are built for.
