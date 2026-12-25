# Roamer

Roamer runs apps on another Linux or Windows computer. Their windows show on your own
desktop, as if the apps were on your computer.

## Set up

Do this on both computers.

1. [Download Roamer](docs/using.md#set-up), unpack it, and open `roamer-gui`.
2. Choose whether this computer uses apps or shares its own, and click **Set up**.

## Pair

1. On the computer with the apps, choose the apps to share and click **Get a pairing code**.
   Share a terminal or a file manager only if others may start everything.
2. On the other one, click **Pair with a computer**, and enter the address and the code.

## Use

Click **Launch** next to an app. **Disconnect** keeps it running over there. **End** closes
it, and unsaved work is lost.

The same in a terminal:

```sh
roamer apps HOST
roamer launch HOST APP
```

## Remove

Save your work, open **Set up Roamer**, and click **Undo**.

## Read more

- [Use Roamer](docs/using.md): what you need, and all commands
- [Linux host](docs/linux-host.md), [Windows host](docs/windows-host.md), [Windows client](docs/windows-client.md)
- [How it works, its security and its limits](docs/architecture.md)
- [Develop](docs/develop.md)

## Licence

[Apache-2.0](LICENSE), and [GPL-3.0-or-later](crates/compositor/LICENSE) for the
compositor. [All licences](docs/develop.md#licences).
