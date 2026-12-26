/* Adds commands to $player that manage SSH keys and MCP tokens.
 * `ferromoo init` runs this as the wizard.
 *
 * The verbs do not have the `x' bit, so only a typed command can run them.
 * A program that another player wrote cannot call them for you.
 */
if (typeof(`$player ! E_PROPNF') != OBJ)
  return "There is no $player. The extra commands are not added.";
endif
added = {};
for spec in ({{"@ssh-key*s", {
  "\"@ssh-keys               list your keys\";",
  "\"@ssh-key add <key>      add a line from ~/.ssh/id_ed25519.pub\";",
  "\"@ssh-key remove <id>    remove a key\";",
  "if (player != this)",
  "return;",
  "endif",
  "if (args && args[1] == \"add\" && length(args) >= 3)",
  "id = `add_ssh_key(player, $string_utils:from_list(args[2..$], \" \")) ! E_INVARG';",
  "notify(player, typeof(id) == ERR ? \"That is not a public key. Use a line from a .pub file.\" | tostr(\"Added \", id, \".\"));",
  "elseif (args && args[1] == \"remove\" && length(args) == 2)",
  "notify(player, typeof(`revoke_credential(player, args[2]) ! E_INVARG') == ERR ? \"You have no key with that id.\" | \"Removed.\");",
  "elseif (args)",
  "notify(player, tostr(\"Usage:  \", verb, \" [add <public key> | remove <id>]\"));",
  "else",
  "n = 0;",
  "for c in (credentials(player))",
  "if (c[2] == \"ssh-key\")",
  "n = n + 1;",
  "notify(player, tostr(c[1], \"  \", c[3], \"  added \", ctime(c[4]), c[5] ? \"  last used \" + ctime(c[5]) | \"  never used\"));",
  "endif",
  "endfor",
  "notify(player, tostr(\"You have \", n, n == 1 ? \" SSH key.\" | \" SSH keys.\"));",
  "endif"}},
 {"@token*s", {
  "\"@tokens                 list your MCP tokens\";",
  "\"@token new <label>      make a token for an agent\";",
  "\"@token revoke <id>      revoke a token\";",
  "if (player != this)",
  "return;",
  "endif",
  "if (args && args[1] == \"new\")",
  "token = create_token(player, $string_utils:from_list(args[2..$], \" \"));",
  "notify(player, \"An agent with this token can do all that you can do. It is shown only one time:\");",
  "notify(player, token);",
  "elseif (args && args[1] == \"revoke\" && length(args) == 2)",
  "notify(player, typeof(`revoke_credential(player, args[2]) ! E_INVARG') == ERR ? \"You have no token with that id.\" | \"Revoked.\");",
  "elseif (args)",
  "notify(player, tostr(\"Usage:  \", verb, \" [new <label> | revoke <id>]\"));",
  "else",
  "n = 0;",
  "for c in (credentials(player))",
  "if (c[2] == \"token\")",
  "n = n + 1;",
  "notify(player, tostr(c[1], \"  \", c[3], \"  added \", ctime(c[4]), c[5] ? \"  last used \" + ctime(c[5]) | \"  never used\"));",
  "endif",
  "endfor",
  "notify(player, tostr(\"You have \", n, n == 1 ? \" token.\" | \" tokens.\"));",
  "endif"}}})
  {names, code} = spec;
  if (names in verbs($player))
    continue;
  endif
  add_verb($player, {player, "rd", names}, {"any", "any", "any"});
  if (errs = set_verb_code($player, length(verbs($player)), code))
    raise(E_INVARG, tostr(names, ": ", errs[1]));
  endif
  added = {@added, names};
endfor
return tostr("Added ", length(added), " commands to $player: @ssh-key and @token.");
