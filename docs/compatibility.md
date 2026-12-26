# Compatibility with LambdaMOO

## Tests

Each script starts from the same LambdaCore database on both servers.

| Script | What it compares |
| --- | --- |
| `fuzz.py` | Random programs: results, errors, tracebacks, tick counts and listed code |
| `perms.py` | Permission checks: 4 kinds of player, 5 objects and 135 operations, with and without `$server_options.protect_*` |
| `session.py` | 185 LambdaCore commands from two players |
| `tasks.py` | Tasks that suspend on one server and finish on the other, in both directions |

To run them, build LambdaMOO 1.8.1, then run `restart.sh ORACLE_DIR CORE_DB`
and the script. `cargo test` has a smaller set that does not need LambdaMOO.

## Database files

The server reads format versions 0 to 4 and writes version 4. LambdaMOO 1.8
can load the result if the programs use only its functions and the integers
fit in 32 bits. Formats of other servers, such as ToastStunt and Stunt, are
not supported. That includes maps, WAIFs and anonymous objects.

## Differences

- Integers have 64 bits. `--int32` restores 32 bits.
- Strings are Unicode, and an index counts characters.
- `crypt()` with one argument makes a bcrypt hash. It still checks old hashes.
  `--classic-crypt` restores the old hash. Use it if a core stores or compares
  only the first two characters as a salt.
- A string can have at most 64 MB and a list at most 16 million elements.
  Beyond that, the operation raises `E_QUOTA`.
- `open_network_connection()` needs `--outbound`. The task suspends while the
  server connects.
- `connection_name()` has the IP address of the client, not its host name.
- `.program` checks your permission again when you end the program.
- `disassemble()` prints another format.
- `memory_usage()` returns an empty list.
- `-0.0` keeps its sign if the same verb also has `0.0`.
- If ticks run out in a nested indexed assignment, the traceback has the right
  line. LambdaMOO reports a line after the end of the verb.

## Added functions

| Function | Result |
| --- | --- |
| `chr(INT)`, `ord(STR)` | A character from its code, and the reverse. `chr(27)` starts an ANSI sequence. |
| `create_token(player [, label])` | A new MCP token |
| `add_ssh_key(player, key)` | The fingerprint of the key |
| `credentials(player)` | `{{id, kind, label, created, last_used}, ...}` |
| `revoke_credential(player, id)` | 0 |

The credential functions need a wizard or the player's own permissions.

The server calls `#0:do_credential_login(player)` when a player connects
without a password check. If the verb does not return the player, the server
refuses the login. `init` adds a verb that follows the rules of LambdaCore. In
another core, write this verb yourself, because without it a banned player can
connect with a key.

## Escape sequences

The server lets colors, styles, cursor movement and web links through to the
terminal. It removes sequences that write the clipboard, change the title or
make the terminal answer. It resets the style at the end of each line.
