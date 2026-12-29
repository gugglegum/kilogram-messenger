// Windowed .NET Framework 4.8 companion. Only stdin is accepted for media.
// No paths, URLs, profile or chat text are passed on the command line.
using System;
using System.IO;
using System.Text;
using System.Diagnostics;
using System.Windows;
using System.Windows.Input;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using System.Runtime.InteropServices;
using Forms = System.Windows.Forms;

// MFPlay.h, Windows SDK. The player decodes a bounded memory stream, never
// a remote path. Keep COM method order, including the unused entries.
[ComImport, Guid("A714590A-58AF-430a-85BF-44F5EC838D85"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
internal interface IMedia {
    void Play(); void Pause(); void Stop(); void FrameStep();
    void SetPosition(ref Guid units,ref TimeValue t);
    void GetPosition(ref Guid units,out TimeValue t);
    void GetDuration(ref Guid units,out TimeValue t);
    void SetRate(); void GetRate(); void GetSupportedRates(); void GetState();
    void CreateMediaItemFromURL();
    void CreateMediaItemFromObject(IntPtr stream, bool sync, UIntPtr user, out IntPtr item);
    void SetMediaItem(IntPtr item); void ClearMediaItem(); void GetMediaItem();
    void GetVolume(); void SetVolume(float volume); void GetBalance(); void SetBalance();
    void GetMute(); void SetMute(bool mute);
    void GetNativeVideoSize(); void GetIdealVideoSize(); void SetVideoSourceRect(); void GetVideoSourceRect();
    void SetAspectRatioMode(); void GetAspectRatioMode(); void GetVideoWindow(); void UpdateVideo();
    void SetBorderColor(); void GetBorderColor(); void InsertEffect(); void RemoveEffect(); void RemoveAllEffects();
    void Shutdown();
}
[StructLayout(LayoutKind.Explicit,Size=24)]
internal struct TimeValue {
    [FieldOffset(0)] public ushort type;
    [FieldOffset(8)] public long ticks;
}

[ComVisible(true), Guid("766C8FFB-5FDB-4fea-A28D-B912996F51BD"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IMediaEvents {
    [PreserveSig] void OnMediaPlayerEvent(IntPtr header);
}

[ComVisible(true), ClassInterface(ClassInterfaceType.None)]
public sealed class MediaEvents : IMediaEvents {
    public Action<int,int> handler;
    public void OnMediaPlayerEvent(IntPtr p) {
        var action=handler;
        if(action!=null) action(Marshal.ReadInt32(p),Marshal.ReadInt32(p,4));
    }
}

internal sealed class Movie {
    [DllImport("mfplay.dll",PreserveSig=false)]
    static extern void MFPCreateMediaPlayer(IntPtr url,bool start,int options,IMediaEvents events,IntPtr hwnd,out IMedia player);
    [DllImport("shlwapi.dll")]
    static extern IntPtr SHCreateMemStream(byte[] content,uint size);
    [DllImport("mfplat.dll",PreserveSig=false)]
    static extern void MFCreateMFByteStreamOnStream(IntPtr input,out IntPtr stream);
    IMedia media;
    Guid units=Guid.Empty;
    readonly MediaEvents events=new MediaEvents();
    bool mute;
    public Action Opened, Failed, Ended;
    public void Open(byte[] data, Forms.Panel panel, Dispatcher ui) {
        events.handler=delegate(int kind,int result) {
            if(ui.HasShutdownStarted)return;
            ui.BeginInvoke(new Action(delegate {
                if(media==null)return;
                try {
                    if(result<0 || kind==10) Failed();
                    else if(kind==6) { media.SetVolume(.5f); media.Play(); Opened(); }
                    else if(kind==11) Ended();
                } catch(COMException) { Failed(); }
            }));
        };
        MFPCreateMediaPlayer(IntPtr.Zero,false,0,events,panel.Handle,out media);
        IntPtr input=SHCreateMemStream(data,(uint)data.Length);
        if(input==IntPtr.Zero) throw new InvalidDataException();
        IntPtr stream=IntPtr.Zero,item=IntPtr.Zero;
        try {
            MFCreateMFByteStreamOnStream(input,out stream);
            media.CreateMediaItemFromObject(stream,true,UIntPtr.Zero,out item);
            media.SetMediaItem(item);
        } finally {
            if(item!=IntPtr.Zero)Marshal.Release(item);
            if(stream!=IntPtr.Zero)Marshal.Release(stream);
            Marshal.Release(input);
        }
        panel.Resize+=delegate { if(media!=null)Try(delegate {media.UpdateVideo();}); };
    }
    void Try(Action call){try{call();}catch(COMException){Failed();}}
    public void Close() {
        events.handler=null;
        if(media!=null){
            try {media.Shutdown();} catch(COMException) {}
            Marshal.FinalReleaseComObject(media);
            media=null;
        }
    }
    public void Play(){Try(delegate{media.Play();});}
    public void Pause(){Try(delegate{media.Pause();});}
    public bool IsMuted {get{return mute;} set{mute=value; if(media!=null)Try(delegate{media.SetMute(value);});}}
    public double Volume {set{if(media!=null)Try(delegate{media.SetVolume((float)value);});}}
    public TimeSpan Duration {get {TimeValue v; media.GetDuration(ref units,out v);return TimeSpan.FromTicks(v.ticks);}}
    public TimeSpan Position {
        get {try{TimeValue v;media.GetPosition(ref units,out v);return TimeSpan.FromTicks(v.ticks);}catch(COMException){return TimeSpan.Zero;}}
        set {Try(delegate{TimeValue v=new TimeValue{type=20,ticks=value.Ticks};media.SetPosition(ref units,ref v);});}
    }
}

internal sealed class Viewer : Window {
    readonly byte[] data;
    readonly string name;
    readonly Grid stage = new Grid { ClipToBounds = true };
    readonly StackPanel tools = new StackPanel { Orientation = Orientation.Horizontal, HorizontalAlignment = HorizontalAlignment.Center };
    readonly TextBlock status = new TextBlock { Foreground=Brushes.LightGray, VerticalAlignment=VerticalAlignment.Center, Margin=new Thickness(10,0,10,0) };
    readonly Movie player = new Movie();
    readonly DispatcherTimer timer = new DispatcherTimer { Interval=TimeSpan.FromMilliseconds(250) };
    readonly Slider seek = new Slider { Minimum=0, Maximum=1, IsMoveToPointEnabled=true, Width=260, VerticalAlignment=VerticalAlignment.Center };
    Button play;
    bool paused, playing;
    readonly ScaleTransform scale = new ScaleTransform();
    readonly TranslateTransform move = new TranslateTransform();
    Point anchor;

    static Brush Ink(byte b) { return new SolidColorBrush(Color.FromRgb(b,b,b)); }

    static Button Make(string title, string tip, Action run) {
        Button b = new Button { Content=title, ToolTip=tip, Padding=new Thickness(14,7,14,7), Cursor=Cursors.Hand,
            FontSize=15, Background=Ink(42), BorderThickness=new Thickness(0), Foreground=Brushes.White,
            Focusable=false, Margin=new Thickness(3) };
        b.Click += delegate { run(); };
        return b;
    }

    void Save() {
        var dialog = new Microsoft.Win32.SaveFileDialog { FileName=name, Title="Сохранить файл", AddExtension=false,
            OverwritePrompt=true, CheckPathExists=true, ValidateNames=true, Filter="Все файлы|*.*" };
        if (dialog.ShowDialog(this)!=true) return;
        try {
            // Never replace an unrelated file. Preserve Windows' Internet zone
            // for received content on NTFS even if the filename was changed.
            using (var output = new FileStream(dialog.FileName,FileMode.CreateNew,FileAccess.Write,FileShare.None)) {
                output.Write(data,0,data.Length);
                output.Flush(true);
            }
            try { File.WriteAllText(dialog.FileName+":Zone.Identifier","[ZoneTransfer]\r\nZoneId=3\r\n",Encoding.ASCII); }
            catch(IOException) { MessageBox.Show(this,"Диск не поддерживает пометку о файлах из интернета. Открывайте только проверенные файлы."); }
            status.Text="Файл сохранён";
        } catch(Exception) { MessageBox.Show(this,"Не удалось сохранить файл. Выберите доступную папку и новое имя."); }
    }

    void Zoom(double factor) {
        double v = Math.Max(1,Math.Min(8,scale.ScaleX*factor));
        scale.ScaleX=scale.ScaleY=v;
        if(v==1) move.X=move.Y=0;
        status.Text=Math.Round(100*v)+" %";
    }

    void Picture() {
        var bitmap = new BitmapImage();
        using (var stream = new MemoryStream(data)) {
            var info=BitmapDecoder.Create(stream,BitmapCreateOptions.DelayCreation,BitmapCacheOption.None).Frames[0];
            if((long)info.PixelWidth*info.PixelHeight>50000000) throw new InvalidDataException();
            stream.Position=0;
            bitmap.BeginInit();
            bitmap.CacheOption=BitmapCacheOption.OnLoad;
            bitmap.StreamSource=stream;
            if (info.PixelWidth>4096) bitmap.DecodePixelWidth=4096;
            bitmap.EndInit();
            bitmap.Freeze();
        }
        var group=new TransformGroup();
        group.Children.Add(scale);
        group.Children.Add(move);
        var image=new Image { Source=bitmap,Stretch=Stretch.Uniform,StretchDirection=StretchDirection.DownOnly,
            RenderTransform=group,RenderTransformOrigin=new Point(.5,.5) };
        stage.Children.Add(image);
        stage.MouseWheel+=delegate(object s,MouseWheelEventArgs e) { Zoom(e.Delta>0?1.25:.8); };
        stage.MouseLeftButtonDown+=delegate(object s, MouseButtonEventArgs e) {
            if(e.ClickCount==2){ Zoom(scale.ScaleX==1?2:0);return; }
            anchor=e.GetPosition(stage);
            stage.CaptureMouse();
        };
        stage.MouseLeftButtonUp+=delegate { stage.ReleaseMouseCapture(); };
        stage.MouseMove+=delegate(object s,MouseEventArgs e) {
            if(!stage.IsMouseCaptured || scale.ScaleX<=1) return;
            Point next=e.GetPosition(stage);
            move.X+=next.X-anchor.X; move.Y+=next.Y-anchor.Y;
            anchor=next;
        };
        tools.Children.Add(Make("−","Уменьшить",delegate {Zoom(.8);}));
        tools.Children.Add(Make("По размеру окна","Сбросить масштаб",delegate {Zoom(0);}));
        tools.Children.Add(Make("+","Увеличить",delegate {Zoom(1.25);}));
        Zoom(1);
    }

    void Toggle() {
        if(!playing) return;
        if(paused) {player.Play();timer.Start();} else {player.Pause();timer.Stop();}
        paused=!paused;
        play.Content=paused?"▶":"Ⅱ";
    }

    static string Stamp(TimeSpan t) { return ((int)t.TotalMinutes)+":"+t.Seconds.ToString("D2"); }
    void Video() {
        var panel=new Forms.Panel { BackColor=System.Drawing.Color.Black };
        var host=new System.Windows.Forms.Integration.WindowsFormsHost { Child=panel };
        panel.Click+=delegate { Toggle(); };
        play=Make("Ⅱ","Пауза или воспроизведение · Пробел",Toggle);
        tools.Children.Add(play);
        tools.Children.Add(seek);
        tools.Children.Add(Make("Звук","Включить или выключить звук",delegate { player.IsMuted=!player.IsMuted; }));
        var volume=new Slider { Width=78,Minimum=0,Maximum=1,Value=.5, VerticalAlignment=VerticalAlignment.Center,IsMoveToPointEnabled=true };
        volume.ValueChanged+=delegate { player.Volume=volume.Value; };
        tools.Children.Add(volume);
        stage.Children.Add(host);
        seek.PreviewMouseLeftButtonUp+=delegate { if(playing) player.Position=TimeSpan.FromSeconds(seek.Value); };
        player.Opened+=delegate {
            seek.Maximum=player.Duration.TotalSeconds;
            playing=true;
            timer.Start();
        };
        player.Failed+=delegate { timer.Stop(); status.Text="Не удалось воспроизвести · Сохраните файл"; };
        player.Ended+=delegate {timer.Stop();paused=true;play.Content="▶";};
        timer.Tick+=delegate {
            if(!seek.IsMouseCaptureWithin)seek.Value=player.Position.TotalSeconds;
            status.Text=Stamp(player.Position)+" / "+Stamp(TimeSpan.FromSeconds(seek.Maximum));
        };
        Loaded+=delegate {
            try { player.Open(data,panel,Dispatcher); }
            catch(Exception) { player.Failed(); }
        };
    }

    Viewer(string title,byte[] content) {
        name=title;
        data=content;
        Title=name+" — Kilogram";
        WindowStyle=WindowStyle.None;
        WindowState=WindowState.Maximized;
        Background=Ink(19);
        Foreground=Brushes.White;
        FontFamily=new FontFamily("Segoe UI");
        var dock=new DockPanel();
        var header=new DockPanel { Background=Ink(27), LastChildFill=true,Height=60 };
        DockPanel.SetDock(header,Dock.Top);
        var close=Make("✕","Закрыть · Esc",Close);
        var save=Make("↓  Сохранить как…","Сохранить · Ctrl+S",Save);
        DockPanel.SetDock(close,Dock.Right);
        DockPanel.SetDock(save,Dock.Right);
        header.Children.Add(close);
        header.Children.Add(save);
        header.Children.Add(new TextBlock { Text=name,FontSize=16,VerticalAlignment=VerticalAlignment.Center,Margin=new Thickness(22,0,20,0),
            TextTrimming=TextTrimming.CharacterEllipsis });
        dock.Children.Add(header);
        var bar=new Border { Background=Ink(27),Height=64,Child=tools };
        DockPanel.SetDock(bar,Dock.Bottom);
        dock.Children.Add(bar);
        stage.Background=Ink(19);
        dock.Children.Add(stage);
        Content=dock;
        PreviewKeyDown+=delegate(object s,KeyEventArgs e) {
            if(e.Key==Key.Escape)Close();
            if(e.Key==Key.Space)Toggle();
            if(e.Key==Key.S && Keyboard.Modifiers==ModifierKeys.Control)Save();
            if(playing && (e.Key==Key.Left || e.Key==Key.Right))
                player.Position=TimeSpan.FromSeconds(Math.Max(0, Math.Min(seek.Maximum,player.Position.TotalSeconds+(e.Key==Key.Left?-5:5))));
        };
        Closed+=delegate { timer.Stop(); player.Close(); };
        try {
            string ext=Path.GetExtension(name).ToLowerInvariant();
            if((ext==".mp4" || ext==".mov" || ext==".m4v") && data.Length>12 && Encoding.ASCII.GetString(data,4,4)=="ftyp") Video();
            else if(data.Length>8 && ((data[0]==255 && data[1]==216 && data[2]==255)
                || (data[0]==137 && Encoding.ASCII.GetString(data,1,3)=="PNG") || Encoding.ASCII.GetString(data,0,3)=="GIF"
                || (data[0]==66 && data[1]==77))) Picture();
            else {
                WindowState=WindowState.Normal; WindowStyle=WindowStyle.SingleBorderWindow;
                WindowStartupLocation=WindowStartupLocation.CenterScreen; Width=620; Height=320;
                stage.Children.Add(new TextBlock {Text="Файл · "+data.Length.ToString("N0")+" байт\nОткрывайте файлы только от тех, кому доверяете.",
                    Foreground=Brushes.White, FontSize=16, HorizontalAlignment=HorizontalAlignment.Center,
                    VerticalAlignment=VerticalAlignment.Center,TextAlignment=TextAlignment.Center});
            }
        } catch(Exception) { status.Text="Просмотр недоступен. Можно сохранить оригинал."; }
        tools.Children.Add(status);
    }

    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern bool ShowWindowAsync(IntPtr hwnd,int command);

    static void Notify(int pid) {
        using(var owner=Process.GetProcessById(pid))
        using(var icon=new Forms.NotifyIcon())
        using(var lifetime=new Forms.Timer { Interval=9000 }) {
            icon.Icon=System.Drawing.SystemIcons.Information;
            icon.Text="Kilogram";
            icon.Visible=true;
            icon.BalloonTipClicked+=delegate {
                if(!owner.HasExited) {
                    var w=owner.MainWindowHandle;
                    if(w!=IntPtr.Zero) {ShowWindowAsync(w,9);SetForegroundWindow(w);}
                }
                Forms.Application.ExitThread();
            };
            lifetime.Tick+=delegate {Forms.Application.ExitThread();};
            lifetime.Start();
            icon.ShowBalloonTip(7000,"Kilogram","Новое сообщение",Forms.ToolTipIcon.Info);
            Forms.Application.Run();
            icon.Visible=false;
        }
    }

    [STAThread]
    static int Main(string[] args) {
        try {
            if(args.Length!=2) return 2;
            if(args[0]=="notify") { Notify(int.Parse(args[1])); return 0; }
            if(args[0]!="show")return 2;
            using(var input=new BinaryReader(Console.OpenStandardInput())) {
                int n=input.ReadInt32();
                if(n<1 || n>1024)return 2;
                string file=new UTF8Encoding(false,true).GetString(input.ReadBytes(n));
                if(file.IndexOfAny(Path.GetInvalidFileNameChars())>=0 || file=="." || file=="..")return 2;
                int size=input.ReadInt32();
                if(size<=0 || size>16*1024*1024)return 2;
                var bytes=input.ReadBytes(size);
                if(bytes.Length!=size)return 2;
                var view=new Viewer(file,bytes);
                new Application().Run(view);
                return 0;
            }
        } catch(Exception) { return 1; }
    }
}
