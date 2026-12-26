"""A small MOO client that knows when a command has finished."""
import socket

class Moo:
    def __init__(self, port, login="connect wizard", host="127.0.0.1"):
        self.s = socket.create_connection((host, port))
        self.s.settimeout(20)
        self.buf = b""
        if login:
            self.send(login)
            self.send("PREFIX <<<")
            self.send("SUFFIX >>>")
            self.cmd(";1")

    def send(self, line):
        self.s.sendall(line.encode() + b"\r\n")

    def line(self):
        while b"\n" not in self.buf:
            d = self.s.recv(65536)
            if not d:
                raise EOFError
            self.buf += d
        l, self.buf = self.buf.split(b"\n", 1)
        return l.decode("utf-8", "replace").rstrip("\r")

    def cmd(self, line):
        self.send(line)
        while self.line() != "<<<":
            pass
        out = []
        while (l := self.line()) != ">>>":
            out.append(l)
        return out

def quote(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'
