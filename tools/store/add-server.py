"""Saves the test server as a person at a console does: add-server.py <firesend.exe> <name> <user@host:port> <password>
FireSend asks nothing of a script and trusts no new server there, so this answers through a real console (pywinpty)."""
import sys, time
import winpty

exe, name, address, password = sys.argv[1:]
console = winpty.PtyProcess.spawn([exe, 'add', name, address], dimensions=(40, 160))
seen, answers = '', [('Trust this server?', 'y'), ('assword', password)]
end = time.time() + 90
while time.time() < end:
    try:
        seen += console.read(4096)
    except EOFError:
        break
    if answers and answers[0][0] in seen[-600:]:
        console.write(answers.pop(0)[1] + '\r\n')
print(seen.replace(password, '***'))
for _ in range(50):  # the output can end a moment before the program does
    if not console.isalive():
        break
    time.sleep(0.1)
sys.exit(1 if console.isalive() else console.exitstatus)
