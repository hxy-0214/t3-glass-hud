using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;
using Microsoft.Web.WebView2.WinForms;

internal sealed class TestBackground : Form
{
    protected override bool ShowWithoutActivation { get { return true; } }
}

internal static class NativeGlassCheck
{
    [DllImport("user32.dll")] private static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] private static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] private static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] private static extern IntPtr GetAncestor(IntPtr window, uint flag);
    [DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr window, uint flag);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern IntPtr GetWindowLongPtr(IntPtr window, int index);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr window, StringBuilder name, int capacity);
    [DllImport("dwmapi.dll")] private static extern int DwmFlush();

    private static void Require(bool value, string failure)
    {
        if (!value) throw new Exception(failure);
    }

    private static void CheckSessionIdentity(Assembly host)
    {
        var selector = host.GetType("T3GlassHud.T3SessionWindow", true);
        const BindingFlags methods = BindingFlags.Static | BindingFlags.NonPublic;
        var classify = selector.GetMethod("ClassifyProcess", methods);
        var browser = selector.GetMethod("ReadBrowserTitle", methods);
        foreach (string name in new[] { "T3 Code", "T3 Code (Stable)", "T3 Code (Beta)", "T3 Code (Nightly)" })
            Require(classify.Invoke(null, new object[] {name}).ToString() == "Desktop", "Desktop channel was missed.");
        Require(classify.Invoke(null, new object[] {"T3 Code (Nightly) Helper"}).ToString() == "Other",
                "A similarly named process cannot supply a desktop session.");
        Require((string)browser.Invoke(null, new object[] {"Project / Thread - T3 Code (Nightly) v2.4.0 - Microsoft Edge"})
                == "Project / Thread", "A T3 browser caption must retain its project and thread.");
        Require((string)browser.Invoke(null, new object[] {"T3 Code — Mozilla Firefox"}) == "",
                "Opening the T3 browser home page clears the selected session.");
        Require(browser.Invoke(null, new object[] {"Project / Thread - T3 Code documentation - Microsoft Edge"}) == null,
                "An application name inside an unrelated browser title cannot select a session.");
    }

    private static Rectangle HitBounds(Form window)
    {
        using (Graphics graphics = window.CreateGraphics())
            return Rectangle.Round(window.Region.GetBounds(graphics));
    }

    private static bool Hits(Point point, Form window)
    {
        return GetAncestor(WindowFromPoint(point), 2) == window.Handle;
    }

    private static void CheckHit(Process probe, Point point, Form expected, string stage)
    {
        probe.StandardInput.WriteLine(point.X + " " + point.Y);
        var reply = probe.StandardOutput.ReadLineAsync();
        Require(reply.Wait(2000), "The cross-process hit test timed out.");
        string handle = "0x" + expected.Handle.ToInt64().ToString("X");
        Require(reply.Result.StartsWith(handle + " ", StringComparison.Ordinal),
                stage + " at " + point + " hit " + reply.Result + ", expected " + handle + ".");
        Console.WriteLine("Cross-process hit, " + stage + ": " + handle + " (expected)");
    }

    // Sample only the test HUD's interior, above our own solid-color window.
    private static Bitmap Capture(Form window, Rectangle area)
    {
        foreach (Point p in new[] { area.Location, new Point(area.Right-1, area.Top),
                                    new Point(area.Left, area.Bottom-1), new Point(area.Right-1, area.Bottom-1) })
            Require(Hits(p, window), "The test HUD must cover the sample area.");
        var bitmap = new Bitmap(area.Width, area.Height);
        using (Graphics g = Graphics.FromImage(bitmap)) g.CopyFromScreen(area.Location, Point.Empty, area.Size);
        return bitmap;
    }

    private static List<int> Differences(Bitmap a, Bitmap b)
    {
        var changes = new List<int>();
        for (int y = 0; y < a.Height; y += 4)
            for (int x = 0; x < a.Width; x += 4)
                changes.Add(Math.Abs(a.GetPixel(x, y).G - b.GetPixel(x, y).G));
        changes.Sort();
        return changes;
    }

    private static async Task Run(Form window, WebView2 browser, TestBackground back, Process probe)
    {
        bool ready = false;
        for (int i = 0; i < 100 && !ready; ++i)
        {
            await Task.Delay(100);
            ready = browser.CoreWebView2 != null &&
                await browser.CoreWebView2.ExecuteScriptAsync("!!document.getElementById('surface')") == "true";
        }
        Require(ready, "WebView2 did not load the HUD page.");
        browser.CoreWebView2.PostWebMessageAsJson("{\"type\":\"winTitle\",\"title\":\"Native glass fixture\"}");
        await Task.Delay(240);
        Require(await browser.CoreWebView2.ExecuteScriptAsync("window.__hudEdge?.state") == "\"idle\"",
                "The compact test requires the idle telemetry fixture.");
        double scale = GetDpiForWindow(window.Handle) / 96.0;
        Func<int, int> dip = value => (int)Math.Round(value * scale);
        int pad = Math.Max(2, (int)Math.Ceiling(2 * scale));
        Size compact = new Size(dip(54), dip(54)), full = new Size(dip(352), dip(188));
        Size backing = new Size(full.Width + 2 * pad, full.Height + 2 * pad);
        const BindingFlags fields = BindingFlags.Instance | BindingFlags.NonPublic;
        var clipField = window.GetType().GetField("_visibleClip", fields);
        Func<Rectangle> visualClip = () => (Rectangle)clipField.GetValue(window);
        var compactBounds = new Rectangle(pad + full.Width - compact.Width, pad + full.Height - compact.Height,
                                          compact.Width, compact.Height);
        var fullBounds = new Rectangle(new Point(pad, pad), full);
        Require(visualClip() == compactBounds && HitBounds(window) == Rectangle.Inflate(compactBounds, pad, pad),
                "The initial painted disc and padded hit region must align.");
        Require(window.ClientSize == backing && browser.ClientSize == backing,
                "The glass needs a full-size backing surface with a transparent guard pad before the first click.");
        Console.WriteLine("DPI: " + GetDpiForWindow(window.Handle) + ", guard: " + pad + " px, backing: " + backing);
        Rectangle originalFrame = window.Bounds;
        bool resized = false, moved = false, intermediate = false;
        window.SizeChanged += delegate { resized = true; };
        browser.SizeChanged += delegate { resized = true; };
        window.LocationChanged += delegate { moved = true; };
        window.RegionChanged += delegate {
            int width = HitBounds(window).Width - 2 * pad;
            if (width > compact.Width && width < full.Width) intermediate = true;
        };
        Func<Task<string>> click = () => browser.CoreWebView2.ExecuteScriptAsync("document.getElementById('surface').click()");
        Rectangle board = back.Bounds;
        int cell = dip(3), field = board.Width / 4;
        var backdrop = (Form)window.GetType().GetField("_backdrop", fields).GetValue(window);
        foreach (Form layer in new[] {window, backdrop})
        {
            IntPtr owner = GetWindow(layer.Handle, 4);
            uint ownerPid;
            GetWindowThreadProcessId(owner, out ownerPid);
            Require((owner == IntPtr.Zero || ownerPid == Process.GetCurrentProcess().Id)
                    && (GetWindowLongPtr(layer.Handle, -20).ToInt64() & 8) != 0,
                    layer.GetType().Name + " must be topmost and independent of other processes.");
        }
        Require(backdrop.GetType().GetField("_composition", fields).GetValue(backdrop) != null,
                "The packaged HUD must render through Windows.UI.Composition.");
        Func<int,Task> showBoard = async index => {
            int offset = index == 4 ? 3*field + cell : index*field;
            Require(SetWindowPos(back.Handle, backdrop.Handle, board.X-offset, board.Y, board.Width, board.Height, 0x10 | 0x40),
                    "Could not position the test background.");
            back.Refresh(); DwmFlush(); await Task.Delay(650);
        };
        await showBoard(0);
        Rectangle ring = visualClip();
        CheckHit(probe, window.PointToScreen(new Point(ring.Left + ring.Width / 2, ring.Top + ring.Height / 2)),
                window, "compact center → HUD");
        CheckHit(probe, new Point(originalFrame.Left + dip(18), originalFrame.Top + dip(18)),
                back, "outside compact disc → background");
        CheckHit(probe, window.PointToScreen(new Point(ring.Left + dip(3), ring.Top + dip(3))),
                back, "compact bounding-box corner → background");
        Require(backdrop.Visible && backdrop.Bounds == originalFrame &&
                !window.Region.IsVisible(ring.Left, ring.Top), "The clipped backdrop must be live in the compact disc.");
        bool backdropResized = false, backdropMoved = false;
        backdrop.SizeChanged += delegate { backdropResized = true; };
        backdrop.LocationChanged += delegate { backdropMoved = true; };
        bool backdropHidden = false;
        backdrop.VisibleChanged += delegate { backdropHidden |= !backdrop.Visible; };
        var compactRect = window.RectangleToScreen(ring);
        // Bare glass between the digits and the progress arc.
        var discGlass = new Rectangle(compactRect.Left + dip(21), compactRect.Top + dip(12), dip(12), dip(5));
        int discTransmission;
        using (Bitmap blackDisc = Capture(window, discGlass)) {
            await showBoard(1);
            using (Bitmap whiteDisc = Capture(window, discGlass)) {
                var changes = Differences(blackDisc, whiteDisc);
                discTransmission = changes[changes.Count / 2];
                Console.WriteLine("Disc transmission: " + discTransmission + "/255");
            }
        }
        using (var surround = new Bitmap(originalFrame.Width, originalFrame.Height))
        {
            using (Graphics g = Graphics.FromImage(surround))
                g.CopyFromScreen(originalFrame.Location, Point.Empty, surround.Size);
            int dark = 0, sampled = 0;
            for (int y = 0; y < surround.Height; y++)
                for (int x = 0; x < surround.Width; x++) {
                    double dx = x + .5 - ring.Left - ring.Width * .5;
                    double dy = y + .5 - ring.Top - ring.Height * .5;
                    double featherLimit = ring.Width * .5 + 1.5;
                    if (dx*dx + dy*dy <= featherLimit*featherLimit) continue;
                    sampled++;
                    if (surround.GetPixel(x,y).ToArgb() != Color.White.ToArgb()) dark++;
                }
            Console.WriteLine("Non-white pixels outside the compact disc: " + dark + "/" + sampled);
            Require(dark == 0, "Native backdrop leaked outside the disc.");
        }
        await showBoard(3);
        using (Bitmap grid = Capture(window, discGlass))
        {
            await showBoard(4);
            using (Bitmap reversed = Capture(window, discGlass))
            {
                var delta = Differences(grid, reversed);
                int detail = delta[delta.Count * 9 / 10];
                Console.WriteLine("Compact 3-DIP checkerboard reversal (90th percentile): " + detail + "/255");
                Require(detail <= 4 && discTransmission >= 145, "The compact glass must blur fine detail and transmit light.");
            }
        }
        await showBoard(0);
        if (await browser.CoreWebView2.ExecuteScriptAsync("matchMedia('(prefers-reduced-motion: reduce)').matches") == "false")
        {
            // Hold the breath peak so both samples isolate orbital motion.
            await browser.CoreWebView2.ExecuteScriptAsync("window.__hudEdge.setPhase(.18,.25)");
            await Task.Delay(100);
            using (var first = new Bitmap(ring.Width, ring.Height))
            using (var next = new Bitmap(ring.Width, ring.Height))
            using (var quiet = new Bitmap(ring.Width, ring.Height)) {
                using (Graphics g = Graphics.FromImage(first)) g.CopyFromScreen(compactRect.Location, Point.Empty, first.Size);
                await browser.CoreWebView2.ExecuteScriptAsync("document.getElementById('edge-waves').style.visibility='hidden'");
                await Task.Delay(100);
                using (Graphics g = Graphics.FromImage(quiet)) g.CopyFromScreen(compactRect.Location, Point.Empty, quiet.Size);
                await browser.CoreWebView2.ExecuteScriptAsync("document.getElementById('edge-waves').style.visibility=''");
                await browser.CoreWebView2.ExecuteScriptAsync("window.__hudEdge.setPhase(.38,.25)");
                await Task.Delay(100);
                using (Graphics g = Graphics.FromImage(next)) g.CopyFromScreen(compactRect.Location, Point.Empty, next.Size);
                int moving = 0, lit = 0, sampled = 0;
                for (int y = 0; y < ring.Height; y++)
                    for (int x = 0; x < ring.Width; x++) {
                        double dx = x+.5-ring.Width*.5, dy = y+.5-ring.Height*.5;
                        double radius = Math.Sqrt(dx*dx+dy*dy)/scale;
                        if (radius < 22 || radius > 25) continue;
                        sampled++;
                        Color a = first.GetPixel(x,y), b = next.GetPixel(x,y);
                        Color q = quiet.GetPixel(x,y);
                        if (Math.Max(Math.Abs(a.R-q.R), Math.Max(Math.Abs(a.G-q.G), Math.Abs(a.B-q.B))) > 10) lit++;
                        if (Math.Max(Math.Abs(a.R-b.R), Math.Max(Math.Abs(a.G-b.G), Math.Abs(a.B-b.B))) > 10) moving++;
                    }
                Console.WriteLine("Compact rim moving pixels: " + moving + "/" + sampled);
                Console.WriteLine("Compact rim lit pixels: " + lit + "/" + sampled);
                Require(moving > sampled*.06 && lit > sampled*.09 && lit < sampled*.64,
                        "Moving wave banks must leave quiet glass between them.");
            }
            await browser.CoreWebView2.ExecuteScriptAsync("window.__hudEdge.setPhase()");
        }
        var expansion = Stopwatch.StartNew();
        bool checkedMorphHit = false;
        await click();
        while (expansion.ElapsedMilliseconds < 450 && visualClip() != fullBounds)
        {
            Rectangle clip = visualClip();
            if (!checkedMorphHit && clip.Height > dip(72) && clip.Height < dip(150))
            {
                var corner = new Point(clip.Left + dip(3), clip.Top + dip(3));
                Require(!window.Region.IsVisible(corner), "The intermediate probe must be outside the clipped shape.");
                CheckHit(probe, window.PointToScreen(corner), back, "outside mid-morph outline → background");
                checkedMorphHit = true;
            }
            await Task.Delay(12);
        }
        Require(checkedMorphHit, "The independent process must sample a partially expanded shape.");
        Require(visualClip() == fullBounds && HitBounds(window) == Rectangle.Inflate(fullBounds, pad, pad) && backdrop.Visible,
                "The full frosted card must settle within 450 ms.");
        Console.WriteLine("Expanded region settled in " + expansion.ElapsedMilliseconds + " ms");
        Rectangle sample = window.RectangleToScreen(fullBounds);
        sample.Inflate(-dip(20), -dip(20));
        await showBoard(0);
        using (Bitmap black = Capture(window, sample))
        {
            await showBoard(1);
            using (Bitmap white = Capture(window, sample))
            {
                var changes = Differences(black, white);
                int transmission = changes[changes.Count / 2];
                Console.WriteLine("Black-to-white transmission: " + transmission + "/255");
                Require(transmission >= 145 && Math.Abs(discTransmission - transmission) <= 5,
                        "The two glass bodies should transmit similar amounts of background light.");
            }
            await showBoard(2);
            using (Bitmap colors = Capture(window, sample))
            {
                var left = new List<int>(); var right = new List<int>();
                for (int y = 0; y < colors.Height; y += 4)
                    for (int x = colors.Width / 8; x < colors.Width / 3; x += 4) {
                        Color a = colors.GetPixel(x,y), b = colors.GetPixel(colors.Width-1-x,y);
                        left.Add(a.R-a.B); right.Add(b.B-b.R);
                    }
                left.Sort(); right.Sort();
                Console.WriteLine("Warm/cool background contrast: " + left[left.Count/2] + "/" + right[right.Count/2]);
                Require(left[left.Count/2] >= 40 && right[right.Count/2] >= 40, "The colored background has disappeared.");
            }
            await showBoard(3);
            using (Bitmap grid = Capture(window, sample))
            {
                await showBoard(4);
                using (Bitmap reversed = Capture(window, sample))
                {
                    var delta = Differences(grid, reversed);
                    int detail = delta[delta.Count * 9 / 10];
                    Console.WriteLine("3-DIP checkerboard reversal (90th percentile): " + detail + "/255");
                    Require(detail <= 4, "Fine background detail is legible through the glass.");
                }
            }
            await showBoard(0);
            using (Bitmap before = Capture(window, sample))
            {
                for (int i = 0; i < 8; ++i)
                {
                    await click(); await Task.Delay(45 + i % 2 * 17);
                }
                await Task.Delay(450);
                Require(visualClip() == fullBounds && intermediate, "The reveal and its reversals must animate.");
                Require(!resized && !moved && !backdropResized && !backdropMoved &&
                        window.Bounds == originalFrame && backdrop.Bounds == originalFrame,
                        "A morph reallocated or moved a backing window.");
                using (Bitmap after = Capture(window, sample))
                {
                    var changes = Differences(before, after);
                    int mismatches = changes.FindAll(value => value > 8).Count;
                    Require(mismatches <= changes.Count / 1000, "Stale pixels after reversing: " + mismatches);
                    Console.WriteLine("Changed samples after reversing: " + mismatches + "/" + changes.Count);
                }
            }
        }
        var collapse = Stopwatch.StartNew();
        await click();
        while (collapse.ElapsedMilliseconds < 320 && visualClip() != compactBounds) await Task.Delay(12);
        collapse.Stop();
        Require(visualClip() == compactBounds && backdrop.Visible && !backdropHidden &&
                collapse.ElapsedMilliseconds <= 320 &&
                !resized && !moved && !backdropResized && !backdropMoved,
                "The frosted disc must settle within 320 ms with a continuously visible backdrop.");
        Console.WriteLine("Compact region settled in " + collapse.ElapsedMilliseconds + " ms");
    }

    [STAThread]
    private static void Main(string[] args)
    {
        SetProcessDpiAwarenessContext(new IntPtr(-4));
        if (args[0] == "--hit")
        {
            string request;
            while ((request = Console.ReadLine()) != null)
            {
                string[] xy = request.Split(' ');
                var point = new Point(Int32.Parse(xy[0]), Int32.Parse(xy[1]));
                IntPtr hit = GetAncestor(WindowFromPoint(point), 2);
                var name = new StringBuilder(256);
                GetClassName(hit, name, name.Capacity);
                Console.WriteLine("0x" + hit.ToInt64().ToString("X") + " " + name);
            }
            return;
        }
        Application.EnableVisualStyles();
        Rectangle work = Screen.PrimaryScreen.WorkingArea;
        float dpi;
        using (Graphics screen = Graphics.FromHwnd(IntPtr.Zero)) dpi = screen.DpiX;
        Func<int, int> dip = value => (int)Math.Round(value*dpi/96.0);
        int cell = dip(3);
        var frame = new Rectangle(work.Left + work.Width/5, work.Top + work.Height/4, dip(352), dip(188));
        Func<int,int> unscale = value => (int)Math.Round(value*96.0/dpi);
        System.IO.File.WriteAllText(System.IO.Path.Combine(args[1], "settings.json"),
            "{\"dock_mode\":\"t3\",\"offset_right\":700,\"offset_bottom\":800,\"free_right\":" + unscale(work.Right-frame.Right) +
            ",\"free_bottom\":" + unscale(work.Bottom-frame.Bottom) + "}");
        var board = frame;
        board.Inflate(cell*3, dip(54));
        int field = (board.Width + cell*2 - 1)/(cell*2)*(cell*2);
        board.Width = 4*field;
        using (var back = new TestBackground { FormBorderStyle = FormBorderStyle.None, ShowInTaskbar = false,
               StartPosition = FormStartPosition.Manual, AutoScaleMode = AutoScaleMode.None,
               Bounds = board, TopMost = true, BackColor = Color.White })
        {
            back.Paint += delegate(object sender, PaintEventArgs e) {
                e.Graphics.FillRectangle(Brushes.Black, 0, 0, field, board.Height);
                using (var warm = new SolidBrush(Color.FromArgb(226,76,38)))
                using (var cool = new SolidBrush(Color.FromArgb(38,87,229))) {
                    e.Graphics.FillRectangle(warm, 2*field, 0, field/2, board.Height);
                    e.Graphics.FillRectangle(cool, 2*field+field/2, 0, field-field/2, board.Height);
                }
                for (int y = 0; y < board.Height; y += cell)
                    for (int x = 3*field + (y/cell%2)*cell; x < 4*field; x += 2*cell)
                        e.Graphics.FillRectangle(Brushes.Black, x, y, cell, cell);
            };
            back.Show();
            back.Refresh();
            DwmFlush();
            Assembly host = Assembly.LoadFrom("T3GlassHud.exe");
            CheckSessionIdentity(host);
            Type type = host.GetType("T3GlassHud.HudForm", true);
            using (var window = (Form)Activator.CreateInstance(type, new object[] { args[0], args[1] }))
            using (var probe = Process.Start(new ProcessStartInfo(Assembly.GetExecutingAssembly().Location, "--hit") {
                UseShellExecute = false, CreateNoWindow = true, RedirectStandardInput = true, RedirectStandardOutput = true
            }))
            {
                var browser = (WebView2)window.Controls[0];
                window.Shown += async delegate {
                    try { await Run(window, browser, back, probe); Console.WriteLine("Native glass paint: PASS"); }
                    catch (Exception error) { Console.Error.WriteLine(error.Message); Environment.ExitCode = 1; }
                    finally { window.Close(); }
                };
                Application.Run(window);
                probe.StandardInput.Close();
            }
        }
    }
}
