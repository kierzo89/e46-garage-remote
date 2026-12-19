#!/usr/bin/python3
import os,threading,time,subprocess,platform
import gi
gi.require_version('Gtk','3.0')
from gi.repository import Gtk,GLib,Gdk
import ms43_store as m
import ms43_offline

os.umask(0o077)
def writer():
    p=m.Path('/opt/ms4x-flasher/ms4x-flasher')
    if not p.is_file() or not os.access(p,os.X_OK):return None
    with p.open('rb') as f:h=f.read(20)
    if h[:4]==b'\x7fELF' and int.from_bytes(h[18:20],'little')=={'aarch64':183,'x86_64':62}.get(platform.machine()):return p

class App(Gtk.Window):
    def __init__(self):
        super().__init__(title='E46  /  MS43 Backup Studio')
        self.set_default_size(800,760)
        self.set_border_width(22)
        self.connect('delete-event',self.close_request)
        self.connect('destroy',lambda *_:Gtk.main_quit())
        self.busy=False
        self.actions=[]
        self.cancel=threading.Event()
        css=Gtk.CssProvider()
        css.load_from_data(b'''
        window,box {background:#101822;color:#e8eff9}
        label {color:#d9e8fc}
        button {background:#23364c;color:white;border:1px solid #435979;border-radius:8px;padding:9px;text-shadow:none}
        button:hover {background:#335982} button:disabled {opacity:.48}
        #primary,progress {background:#216cd6} #stop {background:#913641}
        #title {font-size:24px;font-weight:bold} #section {color:#83c4ff;font-weight:bold}
        trough,progress {min-height:13px;border-radius:7px}
        textview text {background:#0a111b;color:#c2dcf5;font:13px monospace}
        ''')
        Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(),css,600)
        col=Gtk.Box(orientation=Gtk.Orientation.VERTICAL,spacing=10)
        self.add(col)
        def add(w,expand=False):
            col.pack_start(w,expand,expand,0)
            return w
        def label(t,name=''):
            w=Gtk.Label(label=t,xalign=0)
            w.set_name(name)
            w.set_line_wrap(True)
            w.set_max_width_chars(84)
            return add(w)
        def row(*items):
            bar=add(Gtk.Box(spacing=8,homogeneous=True))
            for title,func in items:
                b=Gtk.Button(label=title)
                b.connect('clicked',lambda _,fn=func:fn())
                bar.pack_start(b,True,True,0)
                self.actions.append(b)
            return bar
        label('MS43   /   Backup Studio','title')
        label('E46  320Ci    •    BMW 7545150    •    Target firmware 430066')
        self.device=label('Checking USB…','section')
        label('READ FROM ECU','section')
        label('Ignition II, engine off. Keep power stable. Other diagnostics cannot use the cable during a read.')
        row(('Identify ECU',lambda:self.start('Identify')),('Read calibration · 64 KiB',lambda:self.start('Calibration')),('Read / resume · 512 KiB',lambda:self.start('Full')))
        self.actions[-1].set_name('primary')
        self.state=label('Ready')
        self.progress=add(Gtk.ProgressBar())
        self.detail=label('Full reads omit 8 KiB of protected data. No ECU writes are sent.')
        row(('Pause read',self.pause),('Open backups',lambda:self.open_folder(m.LIB)),('Test PRG offline',lambda:self.start('Saved IDENT')))
        self.pause_btn=self.actions[-2]
        self.pause_btn.set_name('stop')
        self.pause_btn.set_sensitive(False)
        label('BACKUP TOOLS','section')
        row(('Validate image',lambda:self.choose('Validate')),('Compare with ECU',lambda:self.choose('Compare')),('Export verified copy',lambda:self.choose('Export')))
        label('OFFLINE WRITER   •   FILES ONLY','section')
        row(('Rehearse local write',lambda:self.choose('Rehearse')),('Restore calibration to file',lambda:self.choose('Restore')))
        label('Rehearsal checks a temporary file. Restore creates a new 512 KiB file using your saved calibration. Neither programs the car.')
        if writer():row(('Launch external MS4X Flasher',lambda:subprocess.Popen([str(writer())])),)
        pane=add(Gtk.ScrolledWindow(),True)
        pane.set_min_content_height(135)
        self.view=Gtk.TextView(editable=False,cursor_visible=False,wrap_mode=Gtk.WrapMode.CHAR)
        self.view.set_left_margin(12)
        self.view.set_top_margin(10)
        pane.add(self.view)
        self.buffer=self.view.get_buffer()
        self.ready()
        self.usb()
        GLib.timeout_add_seconds(2,self.usb)

    def usb(self):
        paths=m.e46.detect()
        if len(paths)==1:
            msg='HX cable detected' if os.access(paths[0],6) else 'HX cable needs USB access'
        else:msg='Connect one HX cable  •  File tools work offline'
        self.device.set_text(msg)
        return True

    def ready(self):
        saved=sum(p.stat().st_size for p in m.session().glob('*.part'))
        if saved:
            self.state.set_text(f'Full read checkpoint  •  {saved:,} / 516,096 bytes saved  •  pending verification')
            self.progress.set_fraction(min(saved/516096,1))
        self.log('Only validated exports appear as .bin files. Existing backups are never overwritten.')

    def log(self,msg):
        self.buffer.insert(self.buffer.get_end_iter(),time.strftime('%H:%M:%S')+'   '+msg+'\n')
        self.view.scroll_to_iter(self.buffer.get_end_iter(),0,False,0,0)

    def pause(self):
        self.cancel.set()
        self.pause_btn.set_sensitive(False)
        self.state.set_text('Pausing after this block…')

    def close_request(self,*_):
        if self.busy:
            self.pause()
            return True
        return False

    def open_folder(self,path):
        path.mkdir(parents=True,exist_ok=True)
        subprocess.Popen(['xdg-open',str(path)])

    def choose(self,mode):
        box=Gtk.FileChooserNative.new('Choose a 512 KiB backup to restore into' if mode=='Restore' else 'Choose an MS43 image',self,Gtk.FileChooserAction.OPEN,'Select','Cancel')
        box.set_current_folder(str(m.LIB))
        if box.run()==Gtk.ResponseType.ACCEPT:self.start(mode,m.Path(box.get_filename()))
        box.destroy()

    def start(self,mode,path=None):
        if self.busy:return
        self.busy=True
        self.cancel.clear()
        for b in self.actions:b.set_sensitive(False)
        self.pause_btn.set_label('Pause read' if mode in ('Full','Calibration') else 'Cancel')
        self.pause_btn.set_sensitive(mode in ('Full','Calibration','Compare','Rehearse','Restore'))
        self.progress.set_fraction(0)
        self.state.set_text(mode+' • working…')
        self.detail.set_text('Replaying saved ECU reply…' if mode=='Saved IDENT' else 'Checking file…' if path else 'Checking cable and ECU identity…')
        self.log(mode+'  '+(path.name if path else ''))
        threading.Thread(target=self.worker,args=(mode,path)).start()

    def worker(self,mode,path):
        began=time.monotonic()
        transferred=0
        def report(msg):GLib.idle_add(self.log,msg)
        def update(label,done,total,n):
            nonlocal transferred
            transferred+=n
            elapsed=time.monotonic()-began
            eta=int((total-done)*elapsed/transferred) if transferred else 0
            timing=f'about {eta//60}m {eta%60:02}s left' if transferred>1500 else 'estimating time'
            GLib.idle_add(self.progress.set_fraction,done/total)
            GLib.idle_add(self.state.set_text,f'{label}   •   {100*done/total:.1f}%   •   {done:,} / {total:,} bytes')
            GLib.idle_add(self.detail.set_text,timing+'   •   '+str(int(transferred/max(.01,elapsed)))+' B/s')
        try:
            if mode=='Saved IDENT':
                import ms43_prg
                report('Saved reply • '+ms43_prg.decode(m.IDENT))
                GLib.idle_add(self.finish,True,'Offline IDENT passed • no vehicle connection')
                return
            if mode in ('Rehearse','Restore'):
                folder=ms43_offline.run(path,self.cancel,update,report,restore=mode=='Restore')
                report('Report • '+str(folder/'report.json'))
                GLib.idle_add(self.finish,True,'Offline rehearsal passed' if mode=='Rehearse' else 'New local image verified')
                return
            if path:
                data,info=m.load(path)
                if mode=='Validate':
                    import ms43_profile
                    report(ms43_profile.check(data))
                if mode=='Compare':m.compare(data,self.cancel,update,report)
                if mode=='Export':
                    path=m.save(data,'MS43-430066-'+('calibration' if len(data)==65536 else 'full'))
                    report('Local copy only • no ECU write')
            else:
                path=m.read(mode,self.cancel,update,report)
            if path:
                _,checked=m.load(path)
                if mode=='Compare':m.require(info['sha256']==checked['sha256'],'File changed during comparison')
                info=checked
                report('CRC passed • '+str(info['crc']))
                report(info.get('manifest','No previous SHA-256 available for comparison'))
                report('SHA-256  '+info['sha256'])
                report(str(path))
            GLib.idle_add(self.finish,True,'ECU identity matched' if not path else ('ECU matches • ' if mode=='Compare' else 'File verified • ')+path.name)
        except Exception as exc:
            GLib.idle_add(self.finish,False,str(exc) or type(exc).__name__)

    def finish(self,ok,msg):
        self.busy=False
        for b in self.actions:b.set_sensitive(True)
        self.pause_btn.set_sensitive(False)
        if ok:self.progress.set_fraction(1)
        self.state.set_text(msg)
        self.detail.set_text('No ECU changes made.' if ok else 'Stopped • check the log. Any saved blocks remain on disk.')
        self.log(msg)

if __name__=='__main__':
    window=App()
    window.show_all()
    Gtk.main()
