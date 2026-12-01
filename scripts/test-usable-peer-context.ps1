# Existing read-only token/DPAPI probe, no policy or privilege changes.
if(-not ('TerminalT1Dpapi' -as [type])){Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Principal;

public static class TerminalT1Dpapi
{
    [StructLayout(LayoutKind.Sequential)]
    struct Blob { public int Size; public IntPtr Data; }

    [DllImport("crypt32.dll", SetLastError = true)]
    static extern bool CryptProtectData(ref Blob input, IntPtr description, IntPtr entropy,
        IntPtr reserved, IntPtr prompt, uint flags, out Blob output);

    [DllImport("crypt32.dll", SetLastError = true)]
    static extern bool CryptUnprotectData(ref Blob input, IntPtr description, IntPtr entropy,
        IntPtr reserved, IntPtr prompt, uint flags, out Blob output);

    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr memory);

    public static byte[] Transform(bool protect, byte[] bytes)
    {
        const uint uiForbidden = 1;
        var pin = GCHandle.Alloc(bytes, GCHandleType.Pinned);
        Blob output = new Blob();
        try
        {
            var input = new Blob { Size = bytes.Length, Data = pin.AddrOfPinnedObject() };
            var nil = IntPtr.Zero;
            bool ok = protect
                ? CryptProtectData(ref input, nil, nil, nil, nil, uiForbidden, out output)
                : CryptUnprotectData(ref input, nil, nil, nil, nil, uiForbidden, out output);
            if (!ok) throw new Win32Exception(Marshal.GetLastWin32Error());
            if (output.Data == nil || output.Size <= 0 || output.Size > 4096)
                throw new InvalidOperationException("Unexpected DPAPI output.");
            byte[] copy = new byte[output.Size];
            Marshal.Copy(output.Data, copy, 0, copy.Length);
            return copy;
        }
        finally
        {
            if (output.Data != IntPtr.Zero)
            {
                for (int i = 0; i < output.Size; i++) Marshal.WriteByte(output.Data, i, 0);
                LocalFree(output.Data);
            }
            pin.Free();
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Luid { public uint Low; public int High; }

    [StructLayout(LayoutKind.Sequential)]
    struct TokenStatistics
    {
        public Luid Token, Authentication;
        public long Expiration;
        public int Kind, Impersonation;
        public uint Charged, Available, Groups, Privileges;
        public Luid Modified;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct UnicodeString { public ushort Length, Maximum; public IntPtr Buffer; }

    [StructLayout(LayoutKind.Sequential)]
    struct LogonHeader
    {
        public uint Size;
        public Luid LogonId;
        public UnicodeString User, Domain, Package;
        public uint Kind, Session;
    }

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool GetTokenInformation(IntPtr token, int type, out TokenStatistics data,
        int size, out int written);

    [DllImport("secur32.dll")]
    static extern uint LsaGetLogonSessionData(ref Luid id, out IntPtr data);

    [DllImport("secur32.dll")]
    static extern uint LsaFreeReturnBuffer(IntPtr data);

    [DllImport("advapi32.dll")]
    static extern uint LsaNtStatusToWinError(uint status);

    public static uint[] ReadLogonContext()
    {
        using (var identity = WindowsIdentity.GetCurrent(TokenAccessLevels.Query))
        {
            const int tokenStatistics = 10;
            TokenStatistics stats;
            int written;
            if (!GetTokenInformation(identity.Token, tokenStatistics, out stats,
                Marshal.SizeOf(typeof(TokenStatistics)), out written))
                throw new Win32Exception(Marshal.GetLastWin32Error());
            IntPtr data;
            uint status = LsaGetLogonSessionData(ref stats.Authentication, out data);
            if (status != 0) throw new Win32Exception((int)LsaNtStatusToWinError(status));
            if (data == IntPtr.Zero)
                throw new InvalidOperationException("Missing logon data.");
            try
            {
                if (Marshal.ReadInt32(data) < Marshal.SizeOf(typeof(LogonHeader)))
                    throw new InvalidOperationException("Short logon data.");
                var header = (LogonHeader)Marshal.PtrToStructure(data, typeof(LogonHeader));
                return new uint[] { header.Kind, header.Session };
            }
            finally { LsaFreeReturnBuffer(data); }
        }
    }
}
'@
}
function Get-PeerOrdinaryContext {
 $id=[Security.Principal.WindowsIdentity]::GetCurrent();$context=[TerminalT1Dpapi]::ReadLogonContext()
 $admin=([Security.Principal.WindowsPrincipal]::new($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
 $sample=[byte[]]::new(32);$rng=[Security.Cryptography.RandomNumberGenerator]::Create();$plain=$null;$sealed=$null
 try {
  $rng.GetBytes($sample);$sealed=[TerminalT1Dpapi]::Transform($true,$sample);$plain=[TerminalT1Dpapi]::Transform($false,$sealed)
  $matched=[BitConverter]::ToString($sample) -ceq [BitConverter]::ToString($plain)
  @{host=[Environment]::MachineName;user=$id.Name;sid=$id.User.Value;pid=[Diagnostics.Process]::GetCurrentProcess().Id;started=[Diagnostics.Process]::GetCurrentProcess().StartTime.ToFileTimeUtc();windows_session=[Diagnostics.Process]::GetCurrentProcess().SessionId;logon_type=$context[0];lsa_session=$context[1];administrator=$admin;dpapi_roundtrip=$matched;profile_hive_loaded=(Test-Path -LiteralPath ('Registry::HKEY_USERS\'+$id.User.Value))}
 }finally{foreach($bytes in @($sample,$plain,$sealed)){if($null -ne $bytes){[Array]::Clear($bytes,0,$bytes.Length)}};$rng.Dispose();$id.Dispose()}
}
function Get-PeerNetworkSnapshot {
 return @([Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()|ForEach-Object {
  $adapter=$_;$properties=$adapter.GetIPProperties()
  @{name=$adapter.Name;description=$adapter.Description;status=[string]$adapter.OperationalStatus;type=[string]$adapter.NetworkInterfaceType;mac=$adapter.GetPhysicalAddress().ToString();gateways=@($properties.GatewayAddresses|ForEach-Object{$_.Address.ToString()});addresses=@($properties.UnicastAddresses|Where-Object{$_.Address.AddressFamily -eq [Net.Sockets.AddressFamily]::InterNetwork}|ForEach-Object{@{ip=$_.Address.ToString();mask=$_.IPv4Mask.ToString()}})}
 })
}
