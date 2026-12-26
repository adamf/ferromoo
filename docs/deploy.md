# Deployment on Fly.io

The world is in the memory of one machine, and the file is on one volume. Run
one machine, and keep it on.

```
fly auth login
deploy/fly.sh YOUR-APP
```

The script makes the app, the volume, the addresses and the first password of
the wizard. Then it deploys, and it checks the certificate and the SSH key
exchange. Run it again to deploy a new version. SSH uses a dedicated IPv4
address, which has a monthly price.

The start script makes a LambdaCore world if the volume is empty. After that,
it does not read the password again.

## Encryption

- Fly makes and renews the certificate for HTTPS, and sends HTTP to HTTPS.
- SSH accepts only hybrid post-quantum key exchanges (ML-KEM-768 or
  sntrup761, each with a classical exchange). OpenSSH 9.0 or newer is
  necessary. The host key and the player keys are classical, because OpenSSH
  has no post-quantum signatures.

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
