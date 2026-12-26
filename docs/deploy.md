# Deployment on Fly.io

The world is in the memory of one machine, and the file is on one volume. Run
one machine, and keep it on.

1. Change the name and the region in `fly.toml`. The name is also in `MOO_ARGS`.
2. Create the app and its volume:

```
fly launch --no-deploy --copy-config --name YOUR-APP
fly volumes create moo_data --size 1
```

3. Set the first password of the wizard. It cannot have a space:

```
fly secrets set MOO_WIZARD_PASSWORD=...
```

4. Give the app an address for SSH. A dedicated IPv4 address has a monthly
   price. IPv6 does not:

```
fly ips allocate-v4
fly ips allocate-v6
```

5. Start it with `fly deploy --ha=false`. The option prevents a second machine.
6. Connect to `https://YOUR-APP.fly.dev` or with `ssh wizard@YOUR-APP.fly.dev`.

The start script makes a LambdaCore world if the volume is empty. After that,
it does not read the password again.

## Operation

- The server saves each hour, and also when the machine stops. A crash loses
  the changes since the last save. Set `#0.dump_interval` to a number of
  seconds, at least 60, to save more often.
- The previous save is `/data/world.db.bak`. Fly also makes daily snapshots of
  the volume.
- `/data/world.db.creds.json` has hashes of the tokens and the SSH public keys.
- Telnet is off, because it sends passwords as plain text.

Behind another proxy, use `--host NAME` and `--client-ip-header
x-forwarded-for`. Without the header option, all clients share one address, and
10 bad passwords block everybody for 10 minutes.
