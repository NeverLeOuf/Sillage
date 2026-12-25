"""Imite MangoHud dans un jeu : reçoit :logging=1; / :logging=0; et écrit le même CSV."""
import socket, sys, time
d = sys.argv[1]; s = socket.socket(socket.AF_UNIX); s.bind('\0sillage'); s.listen(5); n = 0
while True:
    c, _ = s.accept(); m = c.recv(100).decode()
    if m == ':logging=1;': n += 1
    elif m == ':logging=0;':
        slow = 2.2 if n % 2 == 0 else 2.0
        f = f'{d}/mon_jeu_2026-12-25_20-15-{n:02d}'
        with open(f + '.csv', 'w') as o:
            o.write('os,cpu,gpu,ram,kernel,driver,cpuscheduler\nCachyOS,7800X3D,7900 XTX,1,2,3,4\nfps,frametime,cpu_load,elapsed\n')
            for i in range(1500): o.write(f'500,{slow if i % 100 else 8},10,{i}\n')
        open(f + '_summary.csv', 'w').write('0.1% Min FPS\n1\n')
    c.close()
