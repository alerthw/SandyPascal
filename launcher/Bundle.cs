using System;
using System.IO;
using System.IO.Compression;
using System.Diagnostics;
using System.Reflection;
using System.Globalization;
using System.Windows.Forms;

[assembly: AssemblyTitle("SandyPascal")]
[assembly: AssemblyVersion("1.0.6.0")]
[assembly: AssemblyProduct("SandyPascal Edition")]
internal static class Bundle {
    const string Version = "1.0.6";
    static bool Ready(string dir) {
        foreach(var name in new[]{"SandyPascal.exe","sp-probe.exe","runtime/vodka.exe","runtime/SDL3.dll","runtime/D3D12/D3D12Core.dll","runtime/bindings.ini","runtime/mods/ViceHook.dll","runtime/mods/SandyTelemetry.asi"})
            if(!File.Exists(Path.Combine(dir,name)))return false;
        return Directory.Exists(Path.Combine(dir,"runtime/shader-replace"));
    }
    static void Extract(string dir) {
        string prefix = Path.GetFullPath(dir)+Path.DirectorySeparatorChar;
        using(var stream=Assembly.GetExecutingAssembly().GetManifestResourceStream("payload.zip"))
        using(var zip=new ZipArchive(stream,ZipArchiveMode.Read)) {
            foreach(var item in zip.Entries) {
                string path=Path.GetFullPath(Path.Combine(prefix,item.FullName));
                if(!path.StartsWith(prefix,StringComparison.OrdinalIgnoreCase))throw new InvalidDataException();
                if(item.Name=="")continue;
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                using(var input=item.Open())
                using(var output=new FileStream(path,FileMode.CreateNew,FileAccess.Write,FileShare.None)){
                    input.CopyTo(output);
                    if(output.Length!=item.Length)throw new InvalidDataException();
                }
            }
        }
        if(!Ready(Path.Combine(dir,"SandyPascal")))throw new InvalidDataException("Incomplete package");
    }
    [STAThread]
    static int Main(string[] args) {
        try {
            if(args.Length==2 && args[0]=="--test-extract"){
                if(Directory.Exists(args[1])) return 2;
                Extract(args[1]); return 0;
            }
            var root=Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"SandyPascalEdition","versions");
            Directory.CreateDirectory(root);
            string version=Path.Combine(root,Version);
            string app=Path.Combine(version,"SandyPascal");
            if(!Ready(app)){
                var stage=Path.Combine(root,Guid.NewGuid().ToString("N"));
                Extract(stage);
                if(Directory.Exists(version) && !Ready(app))
                    Directory.Move(version,version+".previous-"+Guid.NewGuid().ToString("N"));
                try {Directory.Move(stage,version);} catch(IOException){if(!Ready(app))throw;}
            }
            var start=new ProcessStartInfo(Path.Combine(app,"SandyPascal.exe"));
            start.WorkingDirectory=app;
            start.UseShellExecute=false;
            start.EnvironmentVariables["SP_BUNDLE_DIR"]=Path.GetDirectoryName(Application.ExecutablePath);
            Process.Start(start);
            return 0;
        }catch(Exception ex){
            if(args.Length==0)MessageBox.Show((CultureInfo.CurrentUICulture.TwoLetterISOLanguageName=="ru"?
                "Не удалось открыть лаунчер. Проверьте свободное место или распакуйте ZIP.":"Could not open the launcher. Check free space or unpack the portable ZIP.")+"\n\n"+ex.Message,"SandyPascal");
            return 1;
        }
    }
}
