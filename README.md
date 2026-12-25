# Roamer

Roamer runs apps on another Linux or Windows computer. Their windows show on your own
desktop, as if the apps were on your computer.

The computer with the apps is the **host**. The one that shows them is the **client**.
Roamer has a window, `roamer-gui`, and a command, `roamer`. You can use
either, or mix them.

## Download

Do this on both computers.

1. On GitHub, open **Actions** and the newest [CI](.github/workflows/ci.yml) run that has
   passed. You need to be signed in.
2. At the bottom of the page, get `roamer-linux-x86_64` or `roamer-windows-x86_64`.
3. Unpack it into a folder of its own.

[What you need](docs/using.md#what-you-need) lists the systems that work.

## With the window

### Set up

On the host:

1. Start `roamer-gui` and choose **Let others use apps of this computer**.
2. Read the steps and click **Set up**. If something needs a command, it shows that.
3. Click **Choose apps and pair**. On Windows, then click **Open as administrator**.
4. Turn on the apps to share. **A terminal or a file manager can start everything else.**
5. Click **Get a pairing code**.

On the client:

1. Start `roamer-gui` and choose **Use apps from another computer**.
2. Click **Set up**, and then **Pair with a computer**.
3. Enter the address of the host and the code.

### Use

Choose the host at the left.

- **Launch** starts an app and shows it.
- **Disconnect** hides it, and it keeps running on the host. **Show** brings it back.
- **End** closes it, and on a Windows host all other apps from there, too. **Unsaved work
  is lost.**

To start an app without Roamer's window, open the menu **...** next to it and choose **Add
to your menu**. Then it is in the menu of your desktop, or in the Start menu.
**Remove from your menu** takes it away again.

**This computer** has the settings of a host: the apps, the video encoder and the
computers that may connect.

## In the terminal

### Set up

Run these in the folder of the download. On Windows, write `.\roamer.exe` instead of
`./roamer`.

On the host, and on Windows in a PowerShell that runs as administrator:

```sh
./roamer agent setup           # says what it changes, and asks first
./roamer agent apps            # the apps on this computer
./roamer agent publish APP     # share one
./roamer agent pair            # shows a code
```

On the client. `ADDRESS` is the name or the IP address of the host, and `HOST` is what you
want to call it:

```sh
./roamer setup
./roamer pair ADDRESS --name HOST
```

### Use

In a new terminal on the client:

```sh
roamer apps HOST               # what you can start
roamer launch HOST APP         # start it and show it. Ctrl+C disconnects
roamer launch -b HOST APP      # the same, and give the terminal back
roamer sessions HOST           # what is running
roamer connect HOST SESSION    # show it again
roamer close HOST SESSION      # end it. Asks first, because unsaved work is lost
roamer shortcut HOST APP       # add it to the menu of your desktop. --remove undoes that
```

A Windows host with Remote Desktop also asks for a user name and a password once. All apps
of a Windows host share one session, so `roamer close` ends all of them.

## Remove

Save your work first. In the window, open **Set up Roamer** and click **Undo**. In the
terminal, run `roamer agent setup --undo` on the host and `roamer setup --undo` on the
client. [More about removing](docs/using.md#remove).

## Read more

- [All about using it](docs/using.md)
- [Linux host](docs/linux-host.md), [Windows host](docs/windows-host.md), [Windows client](docs/windows-client.md)
- [How it works, its security and its limits](docs/architecture.md)
- [Build and test it](docs/develop.md)

## Licence

[Apache-2.0](LICENSE), and [GPL-3.0-or-later](crates/compositor/LICENSE) for the
compositor. [All licences](docs/develop.md#licences).
