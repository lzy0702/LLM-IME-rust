using System;
using System.Runtime.InteropServices;

// Read-only viewer of the HWiNFO sensors shared memory (Global\HWiNFO_SENS_SM2).
// HWiNFO must be running with Shared Memory Support enabled (HWiNFO64.INI SensorsSM=1).
// FILE_MAP_READ (0x0004) only: the section DACL grants read to standard users;
// write access is denied, so never request ReadWrite.
public class HwInfo {
    [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)]
    public static extern IntPtr OpenFileMappingW(uint access, bool inherit, string name);
    [DllImport("kernel32.dll", SetLastError=true)]
    public static extern IntPtr MapViewOfFile(IntPtr h, uint access, uint offHi, uint offLo, UIntPtr bytes);
    [DllImport("kernel32.dll")]
    public static extern bool UnmapViewOfFile(IntPtr p);
    [DllImport("kernel32.dll")]
    public static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")]
    public static extern UIntPtr VirtualQuery(IntPtr p, out MEMORY_BASIC_INFORMATION info, UIntPtr len);
    [StructLayout(LayoutKind.Sequential)]
    public struct MEMORY_BASIC_INFORMATION {
        public IntPtr BaseAddress;
        public IntPtr AllocationBase;
        public uint AllocationProtect;
        public UIntPtr RegionSize;
        public uint State;
        public uint Protect;
        public uint Type;
    }
    public static byte[] ReadAll() {
        IntPtr h = OpenFileMappingW(0x0004, false, "Global\\HWiNFO_SENS_SM2");
        if (h == IntPtr.Zero) h = OpenFileMappingW(0x0004, false, "Global\\HWiNFO_SENSORS_SM2");
        if (h == IntPtr.Zero) return new byte[0];
        IntPtr p = MapViewOfFile(h, 0x0004, 0, 0, UIntPtr.Zero);
        CloseHandle(h);
        if (p == IntPtr.Zero) return new byte[0];
        MEMORY_BASIC_INFORMATION mbi;
        VirtualQuery(p, out mbi, (UIntPtr)(ulong)Marshal.SizeOf(typeof(MEMORY_BASIC_INFORMATION)));
        long size = (long)mbi.RegionSize;
        byte[] b = new byte[size];
        Marshal.Copy(p, b, 0, (int)size);
        UnmapViewOfFile(p);
        return b;
    }
}