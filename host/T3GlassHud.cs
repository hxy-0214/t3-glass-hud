using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Numerics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;
using Windows.Graphics;
using Windows.Graphics.Effects;
using Windows.UI.Composition;
using Windows.UI.Composition.Desktop;

namespace T3GlassHud
{
    internal static class NativeMethods
    {
        public const int WS_EX_NOREDIRECTIONBITMAP = 0x00200000;
        public const int WS_EX_TOOLWINDOW = 0x00000080;
        public const int WS_EX_NOACTIVATE = 0x08000000;
        public const int WS_EX_TRANSPARENT = 0x00000020;
        [DllImport("winmm.dll")] public static extern uint timeBeginPeriod(uint milliseconds);
        [DllImport("winmm.dll")] public static extern uint timeEndPeriod(uint milliseconds);
        public const int WM_MOUSEACTIVATE = 0x0021;
        public const int WM_NCHITTEST = 0x0084;
        public const int HTTRANSPARENT = -1;
        public const int MA_NOACTIVATE = 3;
        public const int GWLP_HWNDPARENT = -8;
        public const uint SWP_NOACTIVATE = 0x0010;
        public const uint SWP_NOCOPYBITS = 0x0100;
        public const uint SWP_NOZORDER = 0x0004;
        public const uint SWP_SHOWWINDOW = 0x0040;
        public const int DWMWA_TRANSITIONS_FORCEDISABLED = 3;
        public const int DWMWA_CLOAKED = 14;
        public const int DWMWA_USE_HOSTBACKDROPBRUSH = 17;
        public const int DWMWA_USE_IMMERSIVE_DARK_MODE = 20;
        public const int DWMWA_WINDOW_CORNER_PREFERENCE = 33;
        public const int DWMWA_SYSTEMBACKDROP_TYPE = 38;
        public const int DWMWA_BORDER_COLOR = 34;
        public const int DWMWCP_DONOTROUND = 1;
        public const int DWMWCP_ROUND = 2;
        public const int DWMWA_COLOR_NONE = -2;
        public const int DWMSBT_NONE = 1;
        public const int WCA_ACCENT_POLICY = 19;
        public const int ACCENT_ENABLE_BLURBEHIND = 3;
        public const int ACCENT_ENABLE_ACRYLICBLURBEHIND = 4;

        [StructLayout(LayoutKind.Sequential)]
        public struct ACCENT_POLICY
        {
            public int AccentState;
            public int AccentFlags;
            public uint GradientColor;
            public int AnimationId;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct WINDOWCOMPOSITIONATTRIBDATA
        {
            public int Attribute;
            public IntPtr Data;
            public int SizeOfData;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct MARGINS
        {
            public int Left;
            public int Right;
            public int Top;
            public int Bottom;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct RECT
        {
            public int Left;
            public int Top;
            public int Right;
            public int Bottom;
        }

        public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool SetProcessDpiAwarenessContext(IntPtr value);

        [DllImport("user32.dll")]
        public static extern uint GetDpiForWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);

        [DllImport("user32.dll")]
        public static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool IsIconic(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetClassName(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

        [DllImport("user32.dll")]
        public static extern int GetWindowTextLength(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);

        [DllImport("user32.dll")]
        public static extern bool SetWindowPos(IntPtr hWnd, IntPtr hWndInsertAfter, int X, int Y, int cx, int cy, uint uFlags);

        [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
        public static extern IntPtr SetWindowLongPtr(IntPtr hWnd, int nIndex, IntPtr dwNewLong);

        [DllImport("user32.dll")]
        public static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        public static extern int SetWindowCompositionAttribute(IntPtr hwnd, ref WINDOWCOMPOSITIONATTRIBDATA data);

        [DllImport("user32.dll")]
        public static extern short GetAsyncKeyState(int vKey);

        [DllImport("dwmapi.dll")]
        public static extern int DwmSetWindowAttribute(IntPtr hwnd, int attr, ref int attrValue, int attrSize);

        [DllImport("dwmapi.dll")]
        public static extern int DwmGetWindowAttribute(IntPtr hwnd, int attr, out int attrValue, int attrSize);

        [DllImport("dwmapi.dll")]
        public static extern int DwmExtendFrameIntoClientArea(IntPtr hWnd, ref MARGINS pMarInset);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern bool DestroyIcon(IntPtr hIcon);
    }

    [ComImport, Guid("29E691FA-4567-4DCA-B319-D0F207EB6807"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface ICompositorDesktopInterop
    {
        [PreserveSig] int CreateDesktopWindowTarget(IntPtr hwnd, [MarshalAs(UnmanagedType.Bool)] bool isTopmost, out IntPtr target);
    }

    [Guid("2FC57384-A068-44D7-A331-30982FCF7177"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IGraphicsEffectD2D1Interop
    {
        [PreserveSig] int GetEffectId(out Guid id);
        [PreserveSig] int GetNamedPropertyMapping([MarshalAs(UnmanagedType.LPWStr)] string name, out uint index, out uint mapping);
        [PreserveSig] int GetPropertyCount(out uint count);
        [PreserveSig] int GetProperty(uint index, out IntPtr value);
        [PreserveSig] int GetSource(uint index, out IntPtr source);
        [PreserveSig] int GetSourceCount(out uint count);
    }

    [Guid("0657AF73-53FD-47CF-84FF-C8492D2A80A3"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    public interface IGeometrySource2DInterop
    {
        [PreserveSig] int GetGeometry(out IntPtr geometry);
        [PreserveSig] int TryGetGeometryUsingFactory(IntPtr factory, out IntPtr geometry);
    }

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    public sealed class GlassEffect : IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop
    {
        private readonly Guid id;
        private readonly object[] properties;
        private readonly IGraphicsEffectSource[] sources;

        public GlassEffect(string name, string id, object[] properties, params IGraphicsEffectSource[] sources)
        {
            Name = name;
            this.id = new Guid(id);
            this.properties = properties;
            this.sources = sources;
        }

        public string Name { get; set; }
        public int GetEffectId(out Guid value) { value = id; return 0; }
        public int GetNamedPropertyMapping(string name, out uint index, out uint mapping)
        {
            index = mapping = 0;
            return unchecked((int)0x80070057);
        }
        public int GetPropertyCount(out uint count) { count = (uint)properties.Length; return 0; }
        public int GetProperty(uint index, out IntPtr value)
        {
            if (index >= properties.Length) { value = IntPtr.Zero; return unchecked((int)0x80070057); }
            return BackdropComposition.BoxProperty(properties[index], out value);
        }
        public int GetSource(uint index, out IntPtr source)
        {
            if (index >= sources.Length) { source = IntPtr.Zero; return unchecked((int)0x80070057); }
            source = Marshal.GetComInterfaceForObject(sources[index], typeof(IGraphicsEffectSource));
            return 0;
        }
        public int GetSourceCount(out uint count) { count = (uint)sources.Length; return 0; }
    }

    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    internal sealed class GlassContour
    {
        internal struct Corner
        {
            public PointF Start, Control1, Control2, ArcStart, ArcEnd, Control3, Control4, End;
            public RectangleF ArcBounds;
        }

        public readonly Corner[] Corners = new Corner[4];
        public readonly float Radius, StartAngle, SweepAngle;
        public readonly double DiagonalInset;

        public GlassContour(Rectangle bounds, double radius, double smoothing)
        {
            double budget = Math.Min(bounds.Width, bounds.Height) * .5;
            double r = Math.Min(radius, budget);
            double p = Math.Min(r * (1 + smoothing), budget);
            double effective = r > 0 ? Math.Max(0, Math.Min(smoothing, p / r - 1)) : 0;
            double alpha = Math.PI / 4 * effective, beta = Math.PI / 2 * (1 - effective);
            double d = r * (1 - Math.Cos(alpha));
            double c = alpha > 1e-6 ? d / Math.Tan(alpha) : 0;
            double arcStart = r * (1 - Math.Sin(alpha));
            double t = Math.Tan(alpha * .5);
            double ab = Math.Max(0, p - arcStart - c);
            double b = Math.Min(ab, .75 * r * t * (1 + t * t)), a = Math.Max(0, ab - b);
            Radius = (float)r;
            StartAngle = (float)(alpha * 180 / Math.PI - 90);
            SweepAngle = (float)(beta * 180 / Math.PI);
            DiagonalInset = r * (1 - Math.Sqrt(.5));

            // Rotate the top-right construction clockwise at each corner.
            for (int i = 0; i < Corners.Length; i++)
            {
                double x = i < 2 ? bounds.Right : bounds.Left;
                double y = i == 0 || i == 3 ? bounds.Top : bounds.Bottom;
                int cos = i == 0 ? 1 : i == 2 ? -1 : 0;
                int sin = i == 1 ? 1 : i == 3 ? -1 : 0;
                Func<double, double, PointF> at = (u, v) =>
                    new PointF((float)(x + cos * u - sin * v), (float)(y + sin * u + cos * v));
                PointF center = at(-r, r);
                Corners[i] = new Corner {
                    Start = at(-p, 0), Control1 = at(-p + a, 0), Control2 = at(-p + a + b, 0),
                    ArcStart = at(-arcStart, d), ArcEnd = at(-d, arcStart),
                    Control3 = at(0, p - a - b), Control4 = at(0, p - a), End = at(0, p),
                    ArcBounds = new RectangleF(center.X - Radius, center.Y - Radius, 2 * Radius, 2 * Radius)
                };
            }
        }

        public Region CreateRegion()
        {
            using (var path = new GraphicsPath())
            {
                for (int i = 0; i < Corners.Length; i++)
                {
                    var corner = Corners[i];
                    if (StartAngle > -90) path.AddBezier(corner.Start, corner.Control1, corner.Control2, corner.ArcStart);
                    path.AddArc(corner.ArcBounds, StartAngle + 90 * i, SweepAngle);
                    if (StartAngle > -90) path.AddBezier(corner.ArcEnd, corner.Control3, corner.Control4, corner.End);
                }
                path.CloseFigure();
                return new Region(path);
            }
        }
    }

    public sealed class GlassPath : IGeometrySource2D, IGeometrySource2DInterop
    {
        delegate int CreateGeometry(IntPtr instance, out IntPtr result);
        delegate void Begin(IntPtr instance, PointF start, int mode);
        delegate void AddLine(IntPtr instance, PointF point);
        delegate void AddBezier(IntPtr instance, ref Bezier segment);
        delegate void AddArc(IntPtr instance, ref Arc segment);
        delegate void End(IntPtr instance, int mode);
        delegate int Close(IntPtr instance);

        [StructLayout(LayoutKind.Sequential)]
        private struct Bezier { public PointF Control1, Control2, End; }

        [StructLayout(LayoutKind.Sequential)]
        private struct Arc { public PointF End; public SizeF Radius; public float Rotation; public int Sweep, Size; }

        private readonly IntPtr path;
        private readonly GlassContour contour;

        internal GlassPath(IntPtr factory, GlassContour contour)
        {
            this.contour = contour;
            Marshal.ThrowExceptionForHR(Create(factory, out path));
        }

        private int Create(IntPtr factory, out IntPtr geometry)
        {
            int hr = BackdropComposition.Method<CreateGeometry>(factory, 10)(factory, out geometry);
            if (hr < 0) return hr;
            IntPtr sink;
            hr = BackdropComposition.Method<CreateGeometry>(geometry, 17)(geometry, out sink);
            if (hr >= 0)
            {
                try
                {
                    BackdropComposition.Method<Begin>(sink, 5)(sink, contour.Corners[0].Start, 0);
                    var line = BackdropComposition.Method<AddLine>(sink, 10);
                    var bezier = BackdropComposition.Method<AddBezier>(sink, 11);
                    var arc = BackdropComposition.Method<AddArc>(sink, 14);
                    foreach (var corner in contour.Corners)
                    {
                        line(sink, corner.Start);
                        if (contour.StartAngle > -90)
                        {
                            var entry = new Bezier { Control1 = corner.Control1, Control2 = corner.Control2, End = corner.ArcStart };
                            bezier(sink, ref entry);
                        }
                        var turn = new Arc { End = corner.ArcEnd, Radius = new SizeF(contour.Radius, contour.Radius), Sweep = 1 };
                        arc(sink, ref turn);
                        if (contour.StartAngle > -90)
                        {
                            var exit = new Bezier { Control1 = corner.Control3, Control2 = corner.Control4, End = corner.End };
                            bezier(sink, ref exit);
                        }
                    }
                    BackdropComposition.Method<End>(sink, 8)(sink, 1);
                    hr = BackdropComposition.Method<Close>(sink, 9)(sink);
                }
                finally { Marshal.Release(sink); }
            }
            if (hr < 0) { Marshal.Release(geometry); geometry = IntPtr.Zero; }
            return hr;
        }

        public int GetGeometry(out IntPtr geometry)
        {
            geometry = path;
            Marshal.AddRef(geometry);
            return 0;
        }

        public int TryGetGeometryUsingFactory(IntPtr factory, out IntPtr geometry)
        {
            return Create(factory, out geometry);
        }

        ~GlassPath()
        {
            if (path != IntPtr.Zero) Marshal.Release(path);
        }
    }


    internal sealed class BackdropComposition : IDisposable
    {
        [StructLayout(LayoutKind.Sequential)]
        private struct QueueOptions { public int Size, ThreadType, ApartmentType; }

        [DllImport("CoreMessaging.dll")] private static extern int CreateDispatcherQueueController(QueueOptions options, out IntPtr controller);
        [DllImport("d2d1.dll")] private static extern int D2D1CreateFactory(int type, ref Guid iid, IntPtr options, out IntPtr factory);
        [DllImport("combase.dll", CharSet = CharSet.Unicode)] private static extern int WindowsCreateString(string text, uint length, out IntPtr hstring);
        [DllImport("combase.dll")] private static extern int WindowsDeleteString(IntPtr hstring);
        [DllImport("combase.dll")] private static extern int RoGetActivationFactory(IntPtr hstring, ref Guid iid, out IntPtr factory);

        private delegate int BoxFloat(IntPtr instance, float value, out IntPtr box);
        private delegate int BoxUInt(IntPtr instance, uint value, out IntPtr box);
        private delegate int BoxBool(IntPtr instance, byte value, out IntPtr box);
        private delegate int BoxArray(IntPtr instance, uint count, [In] float[] values, out IntPtr box);

        // Each desktop UI thread owns one queue and pumps it through Application.Run.
        [ThreadStatic] private static IntPtr _queue;
        private static IntPtr _propertyFactory;
        private readonly Compositor _compositor;
        private DesktopWindowTarget _target;
        private SpriteVisual _glass;
        private CompositionPathGeometry _geometry;
        private IntPtr _factory;

        internal static T Method<T>(IntPtr instance, int slot) where T : class
        {
            return (T)(object)Marshal.GetDelegateForFunctionPointer(
                Marshal.ReadIntPtr(Marshal.ReadIntPtr(instance), slot * IntPtr.Size), typeof(T));
        }

        private static void EnsurePropertyFactory()
        {
            if (_propertyFactory != IntPtr.Zero) return;
            const string name = "Windows.Foundation.PropertyValue";
            var iid = new Guid("629BDBC8-D932-4FF4-96B9-8D96C5C1E858");
            IntPtr hstring;
            Marshal.ThrowExceptionForHR(WindowsCreateString(name, (uint)name.Length, out hstring));
            try { Marshal.ThrowExceptionForHR(RoGetActivationFactory(hstring, ref iid, out _propertyFactory)); }
            finally { WindowsDeleteString(hstring); }
        }

        internal static int BoxProperty(object value, out IntPtr property)
        {
            // IPropertyValueStatics vtable indices from windows.foundation.h.
            IntPtr boxed;
            int hr;
            if (value is float)
                hr = Method<BoxFloat>(_propertyFactory, 14)(_propertyFactory, (float)value, out boxed);
            else if (value is uint)
                hr = Method<BoxUInt>(_propertyFactory, 11)(_propertyFactory, (uint)value, out boxed);
            else if (value is bool)
                hr = Method<BoxBool>(_propertyFactory, 17)(_propertyFactory, (bool)value ? (byte)1 : (byte)0, out boxed);
            else
            {
                var values = (float[])value;
                hr = Method<BoxArray>(_propertyFactory, 33)(_propertyFactory, (uint)values.Length, values, out boxed);
            }
            property = IntPtr.Zero;
            if (hr < 0) return hr;
            var iid = new Guid("4BD682DD-7554-40E9-9A9B-82654EDE7E62");
            try { return Marshal.QueryInterface(boxed, ref iid, out property); }
            finally { Marshal.Release(boxed); }
        }

        public BackdropComposition(IntPtr hwnd)
        {
            int enabled = 1;
            Marshal.ThrowExceptionForHR(NativeMethods.DwmSetWindowAttribute(hwnd, NativeMethods.DWMWA_USE_HOSTBACKDROPBRUSH, ref enabled, sizeof(int)));
            if (_queue == IntPtr.Zero)
                Marshal.ThrowExceptionForHR(CreateDispatcherQueueController(
                    new QueueOptions { Size = 12, ThreadType = 2 }, out _queue));
            _compositor = new Compositor();
            try
            {
                IntPtr nativeTarget;
                Marshal.ThrowExceptionForHR(((ICompositorDesktopInterop)(object)_compositor)
                    .CreateDesktopWindowTarget(hwnd, true, out nativeTarget));
                try { _target = (DesktopWindowTarget)Marshal.GetObjectForIUnknown(nativeTarget); }
                finally { Marshal.Release(nativeTarget); }

                var factoryId = new Guid("06152247-6F50-465A-9245-118BFD3B6007");
                Marshal.ThrowExceptionForHR(D2D1CreateFactory(1, ref factoryId, IntPtr.Zero, out _factory));
                EnsurePropertyFactory();
                _glass = _compositor.CreateSpriteVisual();
                _geometry = _compositor.CreatePathGeometry();
                _glass.Clip = _compositor.CreateGeometricClip(_geometry);
                _glass.Brush = CreateGlassBrush();
                _target.Root = _glass;
            }
            catch
            {
                Dispose();
                throw;
            }
        }

        private CompositionEffectBrush CreateGlassBrush()
        {
            var blur = new GlassEffect("Blur", "1FEB6D69-2FE6-4AC9-8C58-1D7F93E7A6A5",
                new object[] { 28f, 0u, 1u }, new CompositionEffectSourceParameter("Desktop"));
            var saturation = new GlassEffect("Saturation", "5CB2D9CF-327D-459F-A0CE-40C0B2086BF7",
                new object[] { 1.45f }, blur);
            var tint = new GlassEffect("Tint", "61C23C20-AE69-4D8E-94CF-50078DF638F2",
                new object[] { new float[] { .10f, .14f, .20f, 1f } });
            // Leave room for the shared WebView glass body to attenuate the backdrop.
            var material = new GlassEffect("Glass", "FC151437-049A-4784-A24A-F1C4DAF20987",
                new object[] { new float[] { 0f, .73f, .27f, 0f }, true }, saturation, tint);
            var brush = _compositor.CreateEffectFactory(material).CreateBrush();
            brush.SetSourceParameter("Desktop", _compositor.CreateHostBackdropBrush());
            return brush;
        }

        public void SetClip(Size canvas, GlassContour outline)
        {
            _glass.Size = new Vector2(canvas.Width, canvas.Height);
            _geometry.Path = new CompositionPath(new GlassPath(_factory, outline));
        }

        public void Dispose()
        {
            if (_target != null) _target.Root = null;
            _compositor.Dispose();
            if (_factory != IntPtr.Zero) Marshal.Release(_factory);
        }
    }

    internal sealed class GlassBackdropForm : Form
    {
        private int _appliedAccentState;
        private BackdropComposition _composition;
        public bool SupportsHostBackdrop { get; private set; }

        private static bool HostBackdropSupported()
        {
            var build = Microsoft.Win32.Registry.GetValue(
                @"HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber", null) as string;
            int number;
            return Int32.TryParse(build, out number) && number >= 22000;
        }

        public GlassBackdropForm()
        {
            SupportsHostBackdrop = HostBackdropSupported();
            FormBorderStyle = FormBorderStyle.None;
            ShowInTaskbar = false;
            StartPosition = FormStartPosition.Manual;
            AutoScaleMode = AutoScaleMode.None;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
            BackColor = Color.Black;
        }

        protected override CreateParams CreateParams
        {
            get
            {
                CreateParams cp = base.CreateParams;
                cp.ExStyle |= NativeMethods.WS_EX_TOOLWINDOW
                            | NativeMethods.WS_EX_NOACTIVATE
                            | NativeMethods.WS_EX_TRANSPARENT;
                if (SupportsHostBackdrop) cp.ExStyle |= NativeMethods.WS_EX_NOREDIRECTIONBITMAP;
                return cp;
            }
        }

        protected override bool ShowWithoutActivation
        {
            get { return true; }
        }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            e.Graphics.Clear(Color.FromArgb(0, 0, 0, 0));
        }

        protected override void OnPaint(PaintEventArgs e)
        {
            e.Graphics.Clear(Color.FromArgb(0, 0, 0, 0));
        }

        protected override void WndProc(ref Message m)
        {
            if (m.Msg == NativeMethods.WM_NCHITTEST)
            {
                m.Result = new IntPtr(NativeMethods.HTTRANSPARENT);
                return;
            }
            if (m.Msg == NativeMethods.WM_MOUSEACTIVATE)
            {
                m.Result = (IntPtr)NativeMethods.MA_NOACTIVATE;
                return;
            }
            base.WndProc(ref m);
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);

            int noTrans = 1;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_TRANSITIONS_FORCEDISABLED, ref noTrans, sizeof(int));

            int corner = NativeMethods.DWMWCP_DONOTROUND;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_WINDOW_CORNER_PREFERENCE, ref corner, sizeof(int));

            int border = NativeMethods.DWMWA_COLOR_NONE;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_BORDER_COLOR, ref border, sizeof(int));

            if (SupportsHostBackdrop)
            {
                _composition = new BackdropComposition(Handle);
                return;
            }

            int dark = 1;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_USE_IMMERSIVE_DARK_MODE, ref dark, sizeof(int));
            NativeMethods.MARGINS margins = new NativeMethods.MARGINS
            {
                Left = -1,
                Right = -1,
                Top = -1,
                Bottom = -1
            };
            NativeMethods.DwmExtendFrameIntoClientArea(Handle, ref margins);

            _appliedAccentState = 0;
            ApplyAccent(false);
        }

        protected override void OnHandleDestroyed(EventArgs e)
        {
            if (_composition != null)
            {
                _composition.Dispose();
                _composition = null;
            }
            base.OnHandleDestroyed(e);
        }

        public void SetClip(Size canvas, GlassContour outline, Region region)
        {
            _composition.SetClip(canvas, outline);
            var previous = Region;
            Region = region.Clone();
            if (previous != null) previous.Dispose();
        }

        public void SetMotionMode(bool moving)
        {
            if (!SupportsHostBackdrop) ApplyAccent(moving);
        }

        private void ApplyAccent(bool moving)
        {
            int desiredState = moving ? NativeMethods.ACCENT_ENABLE_BLURBEHIND : NativeMethods.ACCENT_ENABLE_ACRYLICBLURBEHIND;
            if (!IsHandleCreated || _appliedAccentState == desiredState) return;
            var accent = new NativeMethods.ACCENT_POLICY
            {
                AccentState = desiredState,
                AccentFlags = 0,
                GradientColor = 0x18241C16u,
                AnimationId = 0
            };
            int accentSize = Marshal.SizeOf(accent);
            IntPtr accentPtr = Marshal.AllocHGlobal(accentSize);
            try
            {
                Marshal.StructureToPtr(accent, accentPtr, false);
                var data = new NativeMethods.WINDOWCOMPOSITIONATTRIBDATA
                {
                    Attribute = NativeMethods.WCA_ACCENT_POLICY,
                    Data = accentPtr,
                    SizeOfData = accentSize
                };
                NativeMethods.SetWindowCompositionAttribute(Handle, ref data);
                _appliedAccentState = desiredState;
            }
            finally
            {
                Marshal.FreeHGlobal(accentPtr);
            }
        }
    }

    internal sealed class HudForm : Form
    {
        private string _url;
        private readonly string _endpointPath;
        private DateTime _endpointStamp;
        private DateTime _nextEndpointCheck;
        private readonly string _userDataDir;
        private readonly string _settingsPath;
        private readonly JavaScriptSerializer _json = new JavaScriptSerializer();

        private WebView2 _webView;
        private NotifyIcon _tray;
        private ToolStripMenuItem _dockMenuItem;
        private System.Windows.Forms.Timer _followTimer;
        private System.Windows.Forms.Timer _dragTimer;

        private readonly HashSet<uint> _t3Pids = new HashSet<uint>();
        private DateTime _lastPidScan = DateTime.MinValue;
        private IntPtr _t3Hwnd = IntPtr.Zero;
        private IntPtr _currentOwner = IntPtr.Zero;
        private string _lastWinTitle = "";

        private string _dockMode = "t3";
        private int _offsetRight = 28;
        private int _offsetBottom = 22;
        private int _freeRight = 28;
        private int _freeBottom = 64;
        private const int CompactSize = 54;
        private const int DetailWidth = 352;
        private const int DetailHeight = 188;
        private double _panelWidth = CompactSize, _panelHeight = CompactSize;
        private double _morphStartWidth, _morphStartHeight;
        private bool _morphResolutionRaised;
        private Rectangle _backdropBounds;
        private double _currentRadiusDip = 27.0;
        private double _currentSmoothing;
        private Rectangle _visibleClip;
        private GlassContour _clipOutline;
        private double _clipScale;
        private Size _clipCanvas;
        private Rectangle _postedClip;
        private Size _postedCanvas;
        private double _postedScale, _postedWidthProgress, _postedHeightProgress;
        private bool _postedExpanded;
        private bool _expanded, _hasWindowSample;
        private NativeMethods.RECT _sampledRect;
        private readonly Stopwatch _morphClock = new Stopwatch();
        private readonly System.Windows.Forms.Timer _morphTimer = new System.Windows.Forms.Timer { Interval = 12 };
        private Rectangle _lastBounds = Rectangle.Empty;
        private bool _isTopMost = false;
        private GlassBackdropForm _backdrop;
        private IntPtr _backdropOwner = IntPtr.Zero;
        private readonly System.Windows.Forms.Timer _motionSettleTimer = new System.Windows.Forms.Timer { Interval = 160 };

        private bool _dragging = false;
        private Point _dragStartMouse;
        private int _dragStartOffsetR;
        private int _dragStartOffsetB;
        private bool _dragInT3Mode;

        public HudForm(string url, string runtimeRoot)
        {
            _url = url;
            if (String.IsNullOrEmpty(url))
            {
                _endpointPath = Path.Combine(runtimeRoot, "server.json");
                ReadEndpoint();
            }
            _userDataDir = Path.Combine(runtimeRoot, "EBWebView");
            _settingsPath = Path.Combine(runtimeRoot, "settings.json");

            LoadInitialSettings();

            FormBorderStyle = FormBorderStyle.None;
            ShowInTaskbar = false;
            StartPosition = FormStartPosition.Manual;
            AutoScaleMode = AutoScaleMode.None;
            SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.UserPaint | ControlStyles.ResizeRedraw, true);
            BackColor = Color.Black;

            int pad = GuardPad;
            ClientSize = new Size(ScaleDip(DetailWidth) + 2 * pad, ScaleDip(DetailHeight) + 2 * pad);
            Location = new Point(100, 100);

            _backdrop = new GlassBackdropForm();
            _motionSettleTimer.Tick += delegate
            {
                if (!_dragging && !_morphTimer.Enabled)
                {
                    _motionSettleTimer.Stop();
                    if (_backdrop != null && !_backdrop.IsDisposed) _backdrop.SetMotionMode(false);
                }
            };
            InitTray();
            InitWebView();
            InitTimers();
            _morphTimer.Tick += delegate { AdvanceMorph(); };
        }

        protected override CreateParams CreateParams
        {
            get
            {
                CreateParams cp = base.CreateParams;
                cp.ExStyle |= NativeMethods.WS_EX_TOOLWINDOW | NativeMethods.WS_EX_NOACTIVATE;
                // A redirection bitmap on the foreground can cache the glass underneath WebView2.
                if (_backdrop != null && _backdrop.SupportsHostBackdrop) cp.ExStyle |= NativeMethods.WS_EX_NOREDIRECTIONBITMAP;
                return cp;
            }
        }

        protected override bool ShowWithoutActivation
        {
            get { return true; }
        }

        protected override void OnPaintBackground(PaintEventArgs e)
        {
            // Extended glass needs transparent black in the native backing surface.
            e.Graphics.Clear(Color.FromArgb(0, 0, 0, 0));
        }

        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            ApplyDwmGlass();
            _lastBounds = Rectangle.Empty;
            _visibleClip = Rectangle.Empty;
            int pad = GuardPad;
            int width = Math.Min(ClientSize.Width - 2 * pad, ScaleDip(_panelWidth));
            int height = Math.Min(ClientSize.Height - 2 * pad, ScaleDip(_panelHeight));
            ClipToGlass(new Rectangle(ClientSize.Width - pad - width, ClientSize.Height - pad - height, width, height));
        }

        protected override void WndProc(ref Message m)
        {
            if (m.Msg == NativeMethods.WM_MOUSEACTIVATE)
            {
                m.Result = (IntPtr)NativeMethods.MA_NOACTIVATE;
                return;
            }
            base.WndProc(ref m);
        }

        protected override void OnVisibleChanged(EventArgs e)
        {
            base.OnVisibleChanged(e);
            SyncBackdrop();
        }

        protected override void OnFormClosed(FormClosedEventArgs e)
        {
            StopMorph();
            _morphTimer.Dispose();
            _motionSettleTimer.Stop();
            _motionSettleTimer.Dispose();
            if (_followTimer != null) _followTimer.Stop();
            if (_dragTimer != null) _dragTimer.Stop();
            if (_backdrop != null)
            {
                try { _backdrop.Close(); _backdrop.Dispose(); }
                catch { }
                _backdrop = null;
            }
            if (_tray != null)
            {
                _tray.Visible = false;
                _tray.Dispose();
            }
            base.OnFormClosed(e);
        }

        private double WidthProgress { get { return Clamp01((_panelWidth - CompactSize) / (DetailWidth - CompactSize)); } }
        private double HeightProgress { get { return Clamp01((_panelHeight - CompactSize) / (DetailHeight - CompactSize)); } }
        private int GuardPad { get { return Math.Max(2, (int)Math.Ceiling(2 * GetScale())); } }

        private void ClipToGlass(Rectangle clip)
        {
            if (clip.Width <= 0 || clip.Height <= 0) return;
            double scale = GetScale();
            double t = Clamp01((HeightProgress - .30) / .70);
            double k = t * t * (3 - 2 * t);
            double radius = clip.Height / scale * .5 * (1 - k) + 28.0 * k;
            double smoothing = .60 * k;
            bool shapeChanged = clip != _visibleClip || scale != _clipScale ||
                radius != _currentRadiusDip || smoothing != _currentSmoothing;
            if (shapeChanged)
            {
                _clipScale = scale;
                _currentRadiusDip = radius;
                _currentSmoothing = smoothing;
                _clipOutline = new GlassContour(clip, radius * scale, smoothing);
                // The rasterized hit region ends in transparent space beyond the painted contour.
                int pad = GuardPad;
                var hitOutline = new GlassContour(Rectangle.Inflate(clip, pad, pad), radius * scale + pad, smoothing);
                var previous = Region;
                Region = hitOutline.CreateRegion();
                if (previous != null) previous.Dispose();
                _visibleClip = clip;
            }
            if (shapeChanged || ClientSize != _clipCanvas)
            {
                _clipCanvas = ClientSize;
                if (_backdrop != null && _backdrop.SupportsHostBackdrop && _backdrop.IsHandleCreated)
                    _backdrop.SetClip(_clipCanvas, _clipOutline, Region);
            }
            PostGlassClip();
        }

        private void SyncBackdrop(bool updateZOrder = false)
        {
            if (!IsHandleCreated || _backdrop == null || _backdrop.IsDisposed) return;
            bool composition = _backdrop.SupportsHostBackdrop;
            if (!Visible || _visibleClip.Width <= 0 || _lastBounds == Rectangle.Empty ||
                (!composition && WidthProgress == 0 && HeightProgress == 0))
            {
                if (_backdrop.Visible) _backdrop.Hide();
                return;
            }

            Rectangle frame = _lastBounds;
            if (!composition)
            {
                int inset = (int)Math.Ceiling(GetScale() + _clipOutline.DiagonalInset);
                frame = new Rectangle(frame.X + _visibleClip.X + inset, frame.Y + _visibleClip.Y + inset,
                    Math.Max(4, _visibleClip.Width - 2 * inset), Math.Max(4, _visibleClip.Height - 2 * inset));
            }
            bool needsHandle = !_backdrop.IsHandleCreated;
            if (needsHandle) _backdrop.Bounds = frame;
            if (_backdrop.TopMost != _isTopMost)
            {
                _backdrop.TopMost = _isTopMost;
                updateZOrder = true;
            }
            IntPtr backdropHwnd = _backdrop.Handle;
            if (needsHandle && composition) _backdrop.SetClip(ClientSize, _clipOutline, Region);
            if (_backdropOwner != _currentOwner)
            {
                NativeMethods.SetWindowLongPtr(backdropHwnd, NativeMethods.GWLP_HWNDPARENT, _currentOwner);
                _backdropOwner = _currentOwner;
                updateZOrder = true;
            }
            if (!_backdrop.Visible)
            {
                _backdrop.Bounds = frame;
                _backdrop.Show();
                updateZOrder = true;
            }
            if (frame != _backdropBounds || updateZOrder)
            {
                NativeMethods.SetWindowPos(backdropHwnd, Handle, frame.X, frame.Y, frame.Width, frame.Height,
                    NativeMethods.SWP_NOACTIVATE | NativeMethods.SWP_SHOWWINDOW);
                _backdropBounds = frame;
            }
        }

        private void PostGlassClip(bool force = false)
        {
            double scale = GetScale();
            double progress = WidthProgress;
            double heightProgress = HeightProgress;
            Size canvas = ClientSize;
            if (!force && _postedClip == _visibleClip && _postedCanvas == canvas && _postedScale == scale &&
                _postedWidthProgress == progress && _postedHeightProgress == heightProgress && _postedExpanded == _expanded)
                return;
            if (PostToWeb(new {
                type = "glassClip", x = _visibleClip.X / scale, y = _visibleClip.Y / scale,
                width = _visibleClip.Width / scale, height = _visibleClip.Height / scale,
                canvasWidth = canvas.Width / scale, canvasHeight = canvas.Height / scale,
                radius = _currentRadiusDip, smoothing = _currentSmoothing,
                progress = progress, px = progress, py = heightProgress, expanding = _expanded
            }))
            {
                _postedClip = _visibleClip;
                _postedCanvas = canvas;
                _postedScale = scale;
                _postedWidthProgress = progress;
                _postedHeightProgress = heightProgress;
                _postedExpanded = _expanded;
            }
        }

        private void NotifyMotion()
        {
            if (_backdrop == null || _backdrop.IsDisposed || _backdrop.SupportsHostBackdrop) return;
            _backdrop.SetMotionMode(true);
            _motionSettleTimer.Stop();
            _motionSettleTimer.Start();
        }

        private static double Clamp01(double n) { return Math.Max(0, Math.Min(1, n)); }

        private static double Spring(double fraction, double duration, double omega)
        {
            const double damping = .92;
            double decay = omega * damping, frequency = omega * Math.Sqrt(1 - damping * damping);
            Func<double, double> response = t => 1 - Math.Exp(-decay * t) *
                (Math.Cos(frequency * t) + decay / frequency * Math.Sin(frequency * t));
            return Clamp01(response(Clamp01(fraction) * duration) / response(duration));
        }

        private void SetExpanded(bool value, bool animate)
        {
            if (_expanded == value && (animate || !_morphTimer.Enabled)) return;
            _expanded = value;
            _morphStartWidth = _panelWidth;
            _morphStartHeight = _panelHeight;
            if (!animate)
            {
                StopMorph();
                _panelWidth = value ? DetailWidth : CompactSize;
                _panelHeight = value ? DetailHeight : CompactSize;
                UpdatePosition(true);
                return;
            }
            NotifyMotion();
            if (!_morphTimer.Enabled)
            {
                _morphResolutionRaised = NativeMethods.timeBeginPeriod(1) == 0;
                _morphTimer.Start();
            }
            _morphClock.Restart();
        }

        private void StopMorph()
        {
            _morphTimer.Stop();
            _morphClock.Stop();
            if (_morphResolutionRaised) NativeMethods.timeEndPeriod(1);
            _morphResolutionRaised = false;
        }

        private void AdvanceMorph()
        {
            double ms = _morphClock.Elapsed.TotalMilliseconds;
            double duration = _expanded ? 330 : 250;
            double width = Spring(ms / duration, duration / 1000, _expanded ? 18.5 : 16.5);
            double height = _expanded ? Spring((ms - 54) / 276, .276, 16.5) : Spring(ms / 230, .230, 16.5);
            _panelWidth = _morphStartWidth + ((_expanded ? DetailWidth : CompactSize) - _morphStartWidth) * width;
            _panelHeight = _morphStartHeight + ((_expanded ? DetailHeight : CompactSize) - _morphStartHeight) * height;
            if (ms >= duration) StopMorph();
            UpdatePosition(true);
        }

        private void ApplyDwmGlass()
        {
            int dark = 1;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_USE_IMMERSIVE_DARK_MODE, ref dark, sizeof(int));

            // Region defines the animated outline. A second DWM border leaves a rim at the corners.
            int corner = NativeMethods.DWMWCP_DONOTROUND;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_WINDOW_CORNER_PREFERENCE, ref corner, sizeof(int));

            int border = NativeMethods.DWMWA_COLOR_NONE;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_BORDER_COLOR, ref border, sizeof(int));

            // A whole-window system backdrop paints outside a custom HRGN.
            // The extended transparent client still lets the tinted glass show the desktop.
            int backdrop = NativeMethods.DWMSBT_NONE;
            NativeMethods.DwmSetWindowAttribute(Handle, NativeMethods.DWMWA_SYSTEMBACKDROP_TYPE, ref backdrop, sizeof(int));

            if (_backdrop != null && _backdrop.SupportsHostBackdrop) return;

            NativeMethods.MARGINS margins = new NativeMethods.MARGINS
            {
                Left = -1,
                Right = -1,
                Top = -1,
                Bottom = -1
            };
            NativeMethods.DwmExtendFrameIntoClientArea(Handle, ref margins);
        }

        private double GetScale()
        {
            if (!IsHandleCreated) return 1.0;
            uint dpi = NativeMethods.GetDpiForWindow(Handle);
            if (dpi == 0) return 1.0;
            return dpi / 96.0;
        }

        private int ScaleDip(double dip)
        {
            return Math.Max(1, (int)Math.Round(dip * GetScale()));
        }

        private void LoadInitialSettings()
        {
            try
            {
                if (!File.Exists(_settingsPath)) return;
                string raw = File.ReadAllText(_settingsPath, Encoding.UTF8);
                Dictionary<string, object> data = _json.Deserialize<Dictionary<string, object>>(raw);
                if (data == null) return;

                object val;
                if (data.TryGetValue("dock_mode", out val) && val is string)
                {
                    string mode = (string)val;
                    if (mode == "t3" || mode == "global") _dockMode = mode;
                }
                if (data.TryGetValue("offset_right", out val) && val is int) _offsetRight = (int)val;
                if (data.TryGetValue("offset_bottom", out val) && val is int) _offsetBottom = (int)val;
                if (data.TryGetValue("free_right", out val) && val is int) _freeRight = (int)val;
                if (data.TryGetValue("free_bottom", out val) && val is int) _freeBottom = (int)val;

            }
            catch
            {
            }
        }

        private Icon CreateTrayIcon()
        {
            using (Bitmap bmp = new Bitmap(32, 32))
            using (Graphics g = Graphics.FromImage(bmp))
            {
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.Clear(Color.Transparent);
                using (Pen pen = new Pen(Color.FromArgb(235, 94, 234, 212), 3.4f))
                {
                    g.DrawEllipse(pen, 4, 4, 24, 24);
                }
                using (SolidBrush brush = new SolidBrush(Color.FromArgb(240, 229, 231, 235)))
                {
                    Point[] diamond = new Point[]
                    {
                        new Point(16, 10),
                        new Point(22, 16),
                        new Point(16, 22),
                        new Point(10, 16)
                    };
                    g.FillPolygon(brush, diamond);
                }
                IntPtr hIcon = bmp.GetHicon();
                try
                {
                    using (Icon tmp = Icon.FromHandle(hIcon))
                    {
                        return (Icon)tmp.Clone();
                    }
                }
                finally
                {
                    NativeMethods.DestroyIcon(hIcon);
                }
            }
        }

        private void InitTray()
        {
            ContextMenuStrip menu = new ContextMenuStrip();

            _dockMenuItem = new ToolStripMenuItem(DockMenuLabel());
            _dockMenuItem.Click += delegate
            {
                _dockMode = (_dockMode == "t3") ? "global" : "t3";
                _dockMenuItem.Text = DockMenuLabel();
                PostToWeb(new { type = "setDockMode", mode = _dockMode });
                UpdatePosition();
            };
            menu.Items.Add(_dockMenuItem);

            menu.Items.Add("重置停靠位置", null, delegate
            {
                _offsetRight = 28;
                _offsetBottom = 22;
                _freeRight = 28;
                _freeBottom = 64;
                PostOffsetsToWeb();
                UpdatePosition();
            });
            menu.Items.Add(new ToolStripSeparator());
            menu.Items.Add("退出悬浮窗", null, delegate { Application.Exit(); });

            _tray = new NotifyIcon
            {
                Icon = CreateTrayIcon(),
                Text = "T3 Glass HUD",
                ContextMenuStrip = menu,
                Visible = true
            };
        }

        private string DockMenuLabel()
        {
            return _dockMode == "t3" ? "切换为全局桌面置顶" : "切换为吸附 T3 窗口";
        }

        private void ReadEndpoint()
        {
            if (_endpointPath == null) return;
            try
            {
                DateTime stamp = File.GetLastWriteTimeUtc(_endpointPath);
                if (stamp == _endpointStamp) return;
                Dictionary<string, object> record;
                using (var file = new FileStream(_endpointPath, FileMode.Open, FileAccess.Read,
                                                  FileShare.ReadWrite | FileShare.Delete))
                using (var reader = new StreamReader(file, Encoding.UTF8))
                    record = _json.Deserialize<Dictionary<string, object>>(reader.ReadToEnd());
                object portValue, tokenValue;
                if (record == null || !record.TryGetValue("port", out portValue) || !(portValue is int)
                    || !record.TryGetValue("token", out tokenValue)) return;
                int port = (int)portValue;
                string token = tokenValue as string;
                if (port <= 0 || port > 65535 || String.IsNullOrEmpty(token)) return;
                string url = "http://127.0.0.1:" + port + "/?token=" + Uri.EscapeDataString(token);
                if (url != _url)
                {
                    _url = url;
                    if (_webView != null && _webView.CoreWebView2 != null)
                        _webView.CoreWebView2.Navigate(url);
                }
                _endpointStamp = stamp;
            }
            catch (IOException) { }
            catch (ArgumentException) { }
            catch (UnauthorizedAccessException) { }
            catch (InvalidOperationException) { }
        }

        private async void InitWebView()
        {
            _webView = new WebView2
            {
                Dock = DockStyle.Fill,
                DefaultBackgroundColor = Color.Transparent
            };
            Controls.Add(_webView);

            try
            {
                Directory.CreateDirectory(_userDataDir);
                CoreWebView2Environment env = await CoreWebView2Environment.CreateAsync(null, _userDataDir);
                await _webView.EnsureCoreWebView2Async(env);
                CoreWebView2 core = _webView.CoreWebView2;
                core.Settings.AreDefaultContextMenusEnabled = false;
                core.Settings.IsStatusBarEnabled = false;
                core.Settings.AreDevToolsEnabled = false;
                core.Settings.IsZoomControlEnabled = false;
                core.WebMessageReceived += OnWebMessageReceived;
                if (!String.IsNullOrEmpty(_url)) core.Navigate(_url);
            }
            catch (Exception ex)
            {
                MessageBox.Show("WebView2 初始化失败：" + ex.Message, "T3 Glass HUD", MessageBoxButtons.OK, MessageBoxIcon.Error);
                Application.Exit();
            }
        }

        private void InitTimers()
        {
            _followTimer = new System.Windows.Forms.Timer { Interval = 180 };
            _followTimer.Tick += delegate
            {
                if (DateTime.UtcNow >= _nextEndpointCheck)
                {
                    _nextEndpointCheck = DateTime.UtcNow.AddSeconds(2);
                    ReadEndpoint();
                }
                if (!_dragging) UpdatePosition();
            };
            _followTimer.Start();

            _dragTimer = new System.Windows.Forms.Timer { Interval = 16 };
            _dragTimer.Tick += OnDragTick;
        }

        private void OnWebMessageReceived(object sender, CoreWebView2WebMessageReceivedEventArgs e)
        {
            try
            {
                Dictionary<string, object> msg = _json.Deserialize<Dictionary<string, object>>(e.WebMessageAsJson);
                if (msg == null) return;
                object typeObj;
                if (!msg.TryGetValue("type", out typeObj) || !(typeObj is string)) return;
                string type = (string)typeObj;

                if (type == "ready")
                {
                    SetExpanded(false, false);
                    _lastWinTitle = null;
                    UpdatePosition();
                    PostGlassClip(true);
                }
                else if (type == "presentation")
                {
                    object expanded, animate;
                    if (msg.TryGetValue("expanded", out expanded) && expanded is bool)
                        SetExpanded((bool)expanded, msg.TryGetValue("animate", out animate) && animate is bool && (bool)animate);
                }
                else if (type == "dragStart")
                {
                    StartDrag();
                }

            }
            catch
            {
            }
        }

        private bool PostToWeb(object payload)
        {
            try
            {
                if (_webView != null && _webView.CoreWebView2 != null)
                {
                    _webView.CoreWebView2.PostWebMessageAsJson(_json.Serialize(payload));
                    return true;
                }
            }
            catch
            {
            }
            return false;
        }

        private void PostOffsetsToWeb()
        {
            PostToWeb(new
            {
                type = "saveOffsets",
                offsetRight = _offsetRight,
                offsetBottom = _offsetBottom,
                freeRight = _freeRight,
                freeBottom = _freeBottom
            });
        }

        private void StartDrag()
        {
            _dragging = true;
            NotifyMotion();
            _dragStartMouse = Cursor.Position;
            _dragInT3Mode = (_dockMode == "t3" && _t3Hwnd != IntPtr.Zero && NativeMethods.IsWindowVisible(_t3Hwnd) && !NativeMethods.IsIconic(_t3Hwnd));
            _dragStartOffsetR = _dragInT3Mode ? _offsetRight : _freeRight;
            _dragStartOffsetB = _dragInT3Mode ? _offsetBottom : _freeBottom;
            _dragTimer.Start();
        }

        private void OnDragTick(object sender, EventArgs e)
        {
            if (!_dragging)
            {
                _dragTimer.Stop();
                return;
            }

            if ((NativeMethods.GetAsyncKeyState(0x01) & 0x8000) == 0)
            {
                _dragging = false;
                _dragTimer.Stop();
                PostOffsetsToWeb();
                return;
            }

            double scale = GetScale();
            Point cur = Cursor.Position;
            int dxDip = (int)Math.Round((cur.X - _dragStartMouse.X) / scale);
            int dyDip = (int)Math.Round((cur.Y - _dragStartMouse.Y) / scale);

            if (_dragInT3Mode)
            {
                _offsetRight = Math.Max(-100, Math.Min(1200, _dragStartOffsetR - dxDip));
                _offsetBottom = Math.Max(-100, Math.Min(900, _dragStartOffsetB - dyDip));
            }
            else
            {
                _freeRight = Math.Max(0, Math.Min(2000, _dragStartOffsetR - dxDip));
                _freeBottom = Math.Max(0, Math.Min(1400, _dragStartOffsetB - dyDip));
            }
            UpdatePosition();
        }

        private DateTime _lastWindowScan = DateTime.MinValue;
        private uint _foregroundPid;
        private bool _foregroundIsBrowser;

        private void RefreshT3Pids()
        {
            if ((DateTime.UtcNow - _lastPidScan).TotalSeconds < 3) return;
            _lastPidScan = DateTime.UtcNow;
            _t3Pids.Clear();
            foreach (string name in new string[] { "T3 Code (Beta)", "T3 Code" })
            {
                foreach (Process p in Process.GetProcessesByName(name))
                {
                    using (p) { _t3Pids.Add((uint)p.Id); }
                }
            }
        }

        private static string Caption(IntPtr window)
        {
            StringBuilder buffer = new StringBuilder(NativeMethods.GetWindowTextLength(window) + 1);
            NativeMethods.GetWindowText(window, buffer, buffer.Capacity);
            return buffer.ToString();
        }

        private bool IsT3Desktop(IntPtr window, out NativeMethods.RECT rect)
        {
            rect = new NativeMethods.RECT();
            if (window == IntPtr.Zero || !NativeMethods.IsWindowVisible(window)) return false;
            uint pid;
            NativeMethods.GetWindowThreadProcessId(window, out pid);
            if (!_t3Pids.Contains(pid)) return false;
            StringBuilder cls = new StringBuilder(64);
            NativeMethods.GetClassName(window, cls, cls.Capacity);
            int cloaked;
            if (!cls.ToString().StartsWith("Chrome_WidgetWin_", StringComparison.Ordinal)
                || (NativeMethods.DwmGetWindowAttribute(window, NativeMethods.DWMWA_CLOAKED, out cloaked, sizeof(int)) == 0 && cloaked != 0))
                return false;
            return NativeMethods.GetWindowRect(window, out rect) && (NativeMethods.IsIconic(window)
                || (rect.Right - rect.Left >= 320 && rect.Bottom - rect.Top >= 220));
        }

        private string BrowserThreadCaption(IntPtr window)
        {
            uint pid;
            NativeMethods.GetWindowThreadProcessId(window, out pid);
            if (pid != _foregroundPid)
            {
                _foregroundPid = pid;
                _foregroundIsBrowser = false;
                try
                {
                    using (Process p = Process.GetProcessById((int)pid))
                    {
                        string name = p.ProcessName.ToLowerInvariant();
                        _foregroundIsBrowser = name == "msedge" || name == "chrome" || name == "firefox" || name == "brave";
                    }
                }
                catch (ArgumentException) { }
                catch (InvalidOperationException) { }
            }
            if (!_foregroundIsBrowser) return "";
            string text = Caption(window);
            int suffix = text.LastIndexOf(" - T3 Code", StringComparison.OrdinalIgnoreCase);
            return suffix > 0 ? text.Substring(0, suffix) : "";
        }

        private IntPtr FindT3Window(out NativeMethods.RECT rect, out string title)
        {
            RefreshT3Pids();
            IntPtr current = NativeMethods.GetForegroundWindow();
            if (IsT3Desktop(current, out rect)) { title = Caption(current); return current; }
            title = BrowserThreadCaption(current);
            if (title.Length > 0 && NativeMethods.GetWindowRect(current, out rect)) return current;
            if (IsT3Desktop(_t3Hwnd, out rect)) { title = Caption(_t3Hwnd); return _t3Hwnd; }

            title = "";
            IntPtr found = IntPtr.Zero;
            if ((DateTime.UtcNow - _lastWindowScan).TotalSeconds >= 1)
            {
                _lastWindowScan = DateTime.UtcNow;
                NativeMethods.EnumWindows(delegate(IntPtr hwnd, IntPtr unused)
                {
                    NativeMethods.RECT candidate;
                    if (!IsT3Desktop(hwnd, out candidate) || NativeMethods.IsIconic(hwnd)) return true;
                    found = hwnd;
                    return false;
                }, IntPtr.Zero);
            }
            if (found != IntPtr.Zero)
            {
                NativeMethods.GetWindowRect(found, out rect);
                title = Caption(found);
            }
            return found;
        }

        private Rectangle DockBounds(Point anchor, Rectangle workArea, double width, double height)
        {
            int w = ScaleDip(width), h = ScaleDip(height);
            int x = Math.Max(workArea.Left + 4, Math.Min(workArea.Right - w - 4, anchor.X - w));
            int y = Math.Max(workArea.Top + 4, Math.Min(workArea.Bottom - h - 4, anchor.Y - h));
            return new Rectangle(x, y, w, h);
        }

        private void PlacePanel(Point anchor, Rectangle workArea, IntPtr insertAfter, bool updateZOrder)
        {
            // Dock the painted box, then add the transparent backing margin.
            int pad = GuardPad;
            Rectangle frame = Rectangle.Inflate(DockBounds(anchor, workArea, DetailWidth, DetailHeight), pad, pad);
            if (_lastBounds != Rectangle.Empty && frame.Location != _lastBounds.Location) NotifyMotion();
            if (frame != _lastBounds || updateZOrder)
            {
                uint flags = NativeMethods.SWP_NOACTIVATE;
                if (!updateZOrder) flags |= NativeMethods.SWP_NOZORDER;
                if (frame.Size != _lastBounds.Size) flags |= NativeMethods.SWP_NOCOPYBITS;
                _lastBounds = frame;
                NativeMethods.SetWindowPos(Handle, insertAfter, frame.X, frame.Y, frame.Width, frame.Height, flags);
            }
            Rectangle visible = DockBounds(anchor, workArea, _panelWidth, _panelHeight);
            visible.Offset(-frame.X, -frame.Y);
            ClipToGlass(visible);
            SyncBackdrop(updateZOrder);
        }

        private void UpdatePosition(bool animationFrame = false)
        {
            if (!IsHandleCreated) return;

            if (!animationFrame || !_hasWindowSample)
            {
                string caption;
                _t3Hwnd = FindT3Window(out _sampledRect, out caption);
                _hasWindowSample = true;
                if (caption != _lastWinTitle)
                {
                    _lastWinTitle = caption;
                    PostToWeb(new { type = "winTitle", title = caption });
                }
            }
            IntPtr t3Hwnd = _t3Hwnd;
            NativeMethods.RECT t3Rect = _sampledRect;

            if (_dockMode == "t3" && t3Hwnd != IntPtr.Zero)
            {
                if (NativeMethods.IsIconic(t3Hwnd))
                {
                    if (Visible) Hide();
                    return;
                }

                bool ownerChanged = (_currentOwner != t3Hwnd);
                if (ownerChanged)
                {
                    NativeMethods.SetWindowLongPtr(Handle, NativeMethods.GWLP_HWNDPARENT, t3Hwnd);
                    _currentOwner = t3Hwnd;
                }

                if (_isTopMost)
                {
                    _isTopMost = false;
                    NativeMethods.SetWindowPos(Handle, new IntPtr(-2), 0, 0, 0, 0, 0x0001 | 0x0002 | NativeMethods.SWP_NOACTIVATE);
                }

                bool justShown = false;
                if (!Visible)
                {
                    Show();
                    justShown = true;
                }

                var bounds = Rectangle.FromLTRB(t3Rect.Left, t3Rect.Top, t3Rect.Right, t3Rect.Bottom);
                var anchor = new Point(t3Rect.Right - ScaleDip(_offsetRight), t3Rect.Bottom - ScaleDip(_offsetBottom));
                PlacePanel(anchor, Screen.FromRectangle(bounds).WorkingArea, IntPtr.Zero, ownerChanged || justShown);
                return;
            }

            // Global mode or T3 desktop window absent: dock gracefully at primary screen bottom-right.
            if (_currentOwner != IntPtr.Zero)
            {
                NativeMethods.SetWindowLongPtr(Handle, NativeMethods.GWLP_HWNDPARENT, IntPtr.Zero);
                _currentOwner = IntPtr.Zero;
            }

            bool globalShown = false;
            if (!Visible)
            {
                Show();
                globalShown = true;
            }

            Rectangle workArea = Screen.PrimaryScreen.WorkingArea;
            var globalAnchor = new Point(workArea.Right - ScaleDip(_freeRight), workArea.Bottom - ScaleDip(_freeBottom));
            bool needTopMost = !_isTopMost;
            _isTopMost = true;
            PlacePanel(globalAnchor, workArea, needTopMost ? new IntPtr(-1) : IntPtr.Zero, needTopMost || globalShown);
        }
    }

    internal static class Program
    {
        [STAThread]
        private static void Main(string[] args)
        {
            try
            {
                NativeMethods.SetProcessDpiAwarenessContext(new IntPtr(-4));
            }
            catch
            {
            }

            bool createdNew;
            using (Mutex mutex = new Mutex(true, @"Local\T3GlassHudSingleton", out createdNew))
            {
                if (!createdNew) return;

                string url = "";
                for (int i = 0; i < args.Length; i++)
                {
                    if (args[i] == "--url" && i + 1 < args.Length)
                    {
                        url = args[i + 1];
                        break;
                    }
                }

                string profile = Environment.GetEnvironmentVariable("USERPROFILE")
                    ?? Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);
                string runtimeRoot = Path.Combine(profile, ".t3-glass-hud");

                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                Application.Run(new HudForm(url, runtimeRoot));
            }
        }
    }
}
