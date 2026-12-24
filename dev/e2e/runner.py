"""Runs in a terminal of a session, and there runs what the client part asks for."""
import os, subprocess, time

print("ready", flush=True)
while True:
    if os.path.exists("/share/to-run"):
        command = open("/share/to-run").read()
        os.unlink("/share/to-run")
        # xclip stays, and would keep a pipe open.
        with open("/share/ran.new", "wb") as out:
            subprocess.run(command, shell=True, stdout=out, stderr=subprocess.DEVNULL)
        os.rename("/share/ran.new", "/share/ran")
    time.sleep(0.05)
