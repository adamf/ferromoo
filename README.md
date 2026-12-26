# ferromoo

ferromoo is a LambdaMOO server in Rust. It loads LambdaMOO databases and runs
their programs. People connect with SSH or a web browser, and agents connect
with the Model Context Protocol (MCP).

## First start

You need a core database. LambdaCore is at
<https://lambda.moo.mud.org/pub/MOO/LambdaCore-latest.db>.

```
cargo build --release
ferromoo init --core LambdaCore-latest.db --db world.db
ferromoo serve --db world.db
```

`init` prints the password of the wizard. The server listens only on your own
computer until you give it other addresses.

| Access | Address |
| --- | --- |
| Web terminal | <http://127.0.0.1:8080> |
| SSH | `ssh -p 2222 wizard@127.0.0.1` |
| SSH login screen, for guests and new players | `ssh -p 2222 login@127.0.0.1` |
| MCP | `http://127.0.0.1:8080/mcp` |
| Telnet, for old clients | off, use `--telnet 127.0.0.1:7777` |

Players add SSH keys with `@ssh-key add <public key>`.

## Agents

An agent is a normal player. It has the permissions of its character. Give
each agent its own character, because a player can have only one connection.

1. Make the character: `@make-player Robo robo@example.com`
2. If it writes programs, type `@programmer Robo`.
3. Make a token: `;create_token($string_utils:match_player("Robo"), "claude")`
4. Add the server to the agent:

```
claude mcp add --transport http moo http://127.0.0.1:8080/mcp \
  --header "Authorization: Bearer moo_..."
```

Players can make a token for their own character with `@token new <label>`.

## Compatibility

The tests in `tests/differential` run the same input on this server and on
LambdaMOO 1.8.1. See [docs/compatibility.md](docs/compatibility.md) for the
results and for the differences.

## Deployment

`fly.toml` and `Dockerfile` are for Fly.io. See [docs/deploy.md](docs/deploy.md).

## Layout

- `crates/moo-core`: the language, the database, the tasks and the builtin
  functions. It has no network code.
- `crates/ferromoo`: the command, and the telnet, SSH, web and MCP servers.

One thread runs all MOO code, one task at a time. The network code sends it
jobs. A checkpoint copies only the objects that change while another thread
writes the file.

## License

MIT. The browser terminal is xterm.js, which is also under the MIT license.
