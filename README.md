# roamer

a cross-platform app for running apps from other computers to your computer

## setup

### CLI

**in the host**

```
roamer agent setup
roamer agent apps             # lists the apps
roamer agent publish APP      # publish selected app
roamer agent pair             # shares a code for the client to input
```

**in the client**

```
roamer setup
roamer pair ADDRESS --name HOST
```

### GUI

**in the host**

_Set up Roamer_ -> _Let others use apps of this computer_ -> follow the steps -> _Choose apps and pair_

**in the client**

_Set up Roamer_ -> _Use apps of another computer_ -> follow the steps -> _Pair with a computer_

## usage

### CLI

```
roamer apps HOST               # what you can start
roamer launch HOST APP         # start it and show it. Ctrl+C disconnects
roamer launch -b HOST APP      # the same, and give the terminal back
roamer sessions HOST           # what is running
roamer connect HOST SESSION    # show it again
roamer close HOST SESSION      # end it.
roamer shortcut HOST APP       # add it to the menu of your desktop. --remove undoes that
```

### GUI

the buttons should be self-explanatory.

for adding shortcuts, go to the host you wanna connect to and for each app there are three dots, click it and add the shortcut from there.

## i wanna contribute, what should i know beforehand?

read the [docs](docs/). they document pretty much almost every part of roamer.

## FAQ

### ...why?

i think its cool to have a remote desktop that works like Parallels' coherence mode and [WinApps](https://github.com/winapps-org/winapps).

### doesn't RAIL via RDP exist?

roamer is designed to be cross-platform from the start. RDP is also a flawed protocol, we made our own from scratch over at roamer, called roamer stream.

### how good is it so far?

when using the RDP backend, it is equally as good as any other solutions that use RDP with RAIL.

for roamer stream, roamer beats RDP from a Linux host to any client at the moment, but not from a Windows host. on Linux, it's quite straightforward as we could just create a [custom compositor](crates/compositor) that looks invisible from the hosts' main monitor. but on Windows, it's quite the opposite.

## license

Apache-2.0 for everything but the [compositor](crates/compositor/LICENSE), which is licensed under GPL-3.0-or-later
