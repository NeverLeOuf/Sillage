"""Faux portail de bureau : donne un écran PipeWire factice à Sillage."""
import socket, os, subprocess, json, time, dbus, dbus.service, dbus.mainloop.glib
from gi.repository import GLib
dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
I = 'org.freedesktop.portal.ScreenCast'; bus = dbus.SessionBus()
src = None; count = 0
def new_screen():
    # Une source neuve par session, comme le fait un vrai bureau.
    global src, count
    if src: src.kill(); src.wait()
    if os.environ.get('FAUX_ECRAN'):
        src = subprocess.Popen(os.environ['FAUX_ECRAN'].split(), stdout=subprocess.PIPE, text=True); return int(src.stdout.readline())
    count += 1; name = f'ecran{count}'
    src = subprocess.Popen(['gst-launch-1.0', '-q', *'videotestsrc is-live=true pattern=ball ! video/x-raw,format=BGRx,width=1280,height=720,framerate=144/1 ! pipewiresink mode=provide'.split(), f'stream-properties=p,media.class=Video/Source,node.name={name}'])
    for _ in range(50):
        time.sleep(0.1)
        for o in json.loads(subprocess.check_output(['pw-dump'])):
            if ((o.get('info') or {}).get('props') or {}).get('node.name') == name: time.sleep(0.3); return o['id']
class Req(dbus.service.Object):
    @dbus.service.signal('org.freedesktop.portal.Request', signature='ua{sv}')
    def Response(self, r, d): pass
class Ses(dbus.service.Object):
    @dbus.service.method('org.freedesktop.portal.Session')
    def Close(self): print('session fermee', flush=True); self.remove_from_connection()
K = 'org.freedesktop.portal.GlobalShortcuts'
class Base(dbus.service.Object):
    def reply(self, sender, o, d):
        path = f"/org/freedesktop/portal/desktop/request/{sender[1:].replace('.', '_')}/{o['handle_token']}"
        r = Req(bus, path)
        def go(): r.Response(0, dbus.Dictionary(d, signature='sv')); r.remove_from_connection()
        GLib.timeout_add(50, go); return dbus.ObjectPath(path)
class Keys(Base):
    # Accorde les touches demandées. Avec REPERE=1, appuie sur « repère » toutes les 2 secondes.
    @dbus.service.method(K, in_signature='a{sv}', out_signature='o', sender_keyword='s')
    def CreateSession(self, o, s=None):
        p = f"/org/freedesktop/portal/desktop/session/{s[1:].replace('.', '_')}/{o['session_handle_token']}"
        self.keys = Ses(bus, p); return self.reply(s, o, {'session_handle': p})
    @dbus.service.method(K, in_signature='oa(sa{sv})sa{sv}', out_signature='o', sender_keyword='s')
    def BindShortcuts(self, h, wanted, w, o, s=None):
        print('raccourcis', [(str(i), str(d.get('preferred_trigger', ''))) for i, d in wanted], flush=True)
        got = [dbus.Struct((i, dbus.Dictionary({'description': d['description'], 'trigger_description': d.get('preferred_trigger', '')}, signature='sv')), signature='sa{sv}') for i, d in wanted]
        if os.environ.get('REPERE'): GLib.timeout_add(2000, lambda: self.Activated(h, 'mark', 0, {}) or True)
        return self.reply(s, o, {'shortcuts': dbus.Array(got, signature='(sa{sv})')})
    @dbus.service.signal(K, signature='osta{sv}')
    def Activated(self, h, i, t, o): pass
    @dbus.service.signal(K, signature='osta{sv}')
    def Deactivated(self, h, i, t, o): pass
class P(Keys):
    @dbus.service.method(I, in_signature='a{sv}', out_signature='o', sender_keyword='s')
    def CreateSession(self, o, s=None):
        p = f"/org/freedesktop/portal/desktop/session/{s[1:].replace('.', '_')}/{o['session_handle_token']}"
        self.ses = Ses(bus, p); return self.reply(s, o, {'session_handle': p})
    @dbus.service.method(I, in_signature='oa{sv}', out_signature='o', sender_keyword='s')
    def SelectSources(self, h, o, s=None):
        print('selection', {str(k): str(v) for k, v in o.items() if k != 'handle_token'}, flush=True); return self.reply(s, o, {})
    @dbus.service.method(I, in_signature='osa{sv}', out_signature='o', sender_keyword='s')
    def Start(self, h, w, o, s=None):
        st = dbus.Array([dbus.Struct((dbus.UInt32(new_screen()), dbus.Dictionary({'size': dbus.Struct((1920, 1080), signature='ii')}, signature='sv')), signature='ua{sv}')], signature='(ua{sv})')
        return self.reply(s, o, {'streams': st, 'restore_token': 'jeton-1', 'persist_mode': dbus.UInt32(2)})
    @dbus.service.method(I, in_signature='oa{sv}', out_signature='h')
    def OpenPipeWireRemote(self, h, o):
        s = socket.socket(socket.AF_UNIX); s.connect(os.environ['XDG_RUNTIME_DIR'] + '/pipewire-0'); return dbus.types.UnixFd(s)
    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature='ss', out_signature='v')
    def Get(self, i, k): return dbus.UInt32({'version': 5, 'AvailableCursorModes': 7, 'AvailableSourceTypes': 7}[k])
    @dbus.service.method(dbus.PROPERTIES_IFACE, in_signature='s', out_signature='a{sv}')
    def GetAll(self, i): return {k: self.Get(i, k) for k in ('version', 'AvailableCursorModes', 'AvailableSourceTypes')}
n = dbus.service.BusName('org.freedesktop.portal.Desktop', bus); P(bus, '/org/freedesktop/portal/desktop')
GLib.MainLoop().run()
