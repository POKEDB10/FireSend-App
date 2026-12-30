"""Saves the test server as a person at a console does: add-server.py <firesend.exe> <name> <user@host:port> <password>
FireSend asks nothing of a script and trusts no new server there, so this answers through a real console (pywinpty)."""
import os, sys, threading, time
import winpty

exe, name, address, password = sys.argv[1:]
console = winpty.PtyProcess.spawn([exe, 'add', name, address], dimensions=(40, 160))
threading.Timer(60, lambda: console.terminate(force=True)).start()
# A server that is trusted already asks for the password only.
seen, answers = '', {'Trust this server?': 'y', 'Password for': password}
while True:
    try:
        seen += console.read(4096)
    except EOFError:
        break
    for question in [q for q in answers if q in seen]:
        console.write(answers.pop(question) + '\r\n')
print(seen.replace(password, '***'), flush=True)
for _ in range(50):  # the output can end a moment before the program does
    if not console.isalive():
        break
    time.sleep(0.1)
os._exit(1 if console.isalive() else console.exitstatus or 0)
