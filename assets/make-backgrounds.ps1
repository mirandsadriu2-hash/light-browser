# Draws the background pictures from scratch into backgrounds\. Run after changing it.
param([string]$Out = "$PSScriptRoot\backgrounds", [int]$Width = 2400)
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System; using System.Drawing; using System.Drawing.Imaging; using System.Runtime.InteropServices; using System.Threading.Tasks;
public struct C { public double r, g, b;
  public C(double r, double g, double b) { this.r = r; this.g = g; this.b = b; }
  public C(int hex) { r = (hex >> 16 & 255) / 255.0; g = (hex >> 8 & 255) / 255.0; b = (hex & 255) / 255.0; }
  public static C operator +(C a, C b) { return new C(a.r + b.r, a.g + b.g, a.b + b.b); }
  public static C operator *(C a, double k) { return new C(a.r * k, a.g * k, a.b * k); }
  public static C Mix(C a, C b, double t) { t = t < 0 ? 0 : t > 1 ? 1 : t; return a * (1 - t) + b * t; } }
public static class Art {
  public const double A = 1.6;   // width over height; x runs 0..A, y runs 0..1
  static double Px;
  static double Cl(double v) { return v < 0 ? 0 : v > 1 ? 1 : v; }
  static double Sm(double a, double b, double v) { v = Cl((v - a) / (b - a)); return v * v * (3 - 2 * v); }
  static double Hash(int x, int y) { unchecked { uint h = (uint)(x * 374761393 + y * 668265263); h = (h ^ h >> 13) * 1274126177; return ((h ^ h >> 16) & 0xffffff) / 16777215.0; } }
  static double Noise(double x, double y) { int i = (int)Math.Floor(x), j = (int)Math.Floor(y); double u = x - i, v = y - j; u = u * u * (3 - 2 * u); v = v * v * (3 - 2 * v);
    return (Hash(i, j) * (1 - u) + Hash(i + 1, j) * u) * (1 - v) + (Hash(i, j + 1) * (1 - u) + Hash(i + 1, j + 1) * u) * v; }
  static double Fbm(double x, double y, int n) { double s = 0, a = 0.5, t = 0; for (int i = 0; i < n; i++) { s += a * Noise(x, y); t += a; a *= 0.5; x = x * 2.03 + 17.1; y = y * 2.03 + 9.7; } return s / t; }
  static C Ramp(double t, params C[] c) { t = Cl(t) * (c.Length - 1); int i = Math.Min((int)t, c.Length - 2); double f = t - i; return C.Mix(c[i], c[i + 1], f * f * (3 - 2 * f)); }

  static C Waves(double x, double y) {
    C c = Ramp(y * 1.5 + 0.25 * Math.Sin(x * 1.7 + 0.6), new C(0x120b3a), new C(0x2b1a78), new C(0x5a2fb0), new C(0x9a4fd0));
    c = C.Mix(c, new C(0x2fb7d9), 0.75 * Math.Exp(-(Math.Pow(x - 0.25, 2) * 3 + Math.Pow(y - 0.02, 2) * 9)));
    int[,] col = { { 0x3a56d6, 0x7a3fd0 }, { 0x12a3b8, 0x3563dd }, { 0x2fd0a8, 0x0f86b4 }, { 0xffc86b, 0xf2647c }, { 0xf0567a, 0x8f2fae }, { 0x4a1f8c, 0x150f45 } };
    double[] b = { 0.40, 0.50, 0.585, 0.66, 0.77, 0.90 };
    for (int i = 0; i < 6; i++) {
      double p = i * 1.9 + 0.4, f = 2.6 + 0.45 * Math.Sin(i * 2.1);
      double h = b[i] + 0.075 * Math.Sin(x * f + p) + 0.030 * Math.Sin(x * f * 2.3 - p * 1.4);
      double s = 0.075 * f * Math.Cos(x * f + p) + 0.030 * f * 2.3 * Math.Cos(x * f * 2.3 - p * 1.4);
      double d = (y - h) / Math.Sqrt(1 + s * s);
      if (d < 0) c = c * (1 - 0.42 * Math.Exp(d * 26));
      C w = C.Mix(new C(col[i, 0]), new C(col[i, 1]), Sm(0, 1, x / A * 0.8 + d * 1.6 + 0.12 * Math.Sin(x * 2 + i)));
      w = w + new C(1, 1, 1) * (0.20 * Math.Exp(-Math.Max(d, 0) * 60) * (0.5 + 0.5 * Math.Sin(x * 3 + i * 2)));
      w = w * (1 - 0.35 * Sm(0.02, 0.32, d));
      c = C.Mix(c, w, Cl(d / Px + 0.5));
    }
    return c;
  }

  static double Ridge(double x, double seed, double f) { double s = 0, a = 1, t = 0; for (int i = 0; i < 7; i++) { double n = 1 - Math.Abs(2 * Noise(x * f + seed * 7.3 + i * 3.1, seed) - 1); s += a * n * n; t += a; a *= 0.48; f *= 2.07; } return s / t; }
  static C Sky(double x, double y) {
    C c = Ramp(y / 0.60, new C(0x0e1a46), new C(0x27357f), new C(0x6a4fa8), new C(0xd9739f), new C(0xffc493));
    double m = Fbm(x * 1.6 + 3, y * 9 + Fbm(x * 2, y * 4, 3) * 2.2, 6);
    c = C.Mix(c, Ramp(y / 0.60, new C(0x3a4a96), new C(0x8f6cc0), new C(0xf7a3b4), new C(0xffdcb0)), 0.75 * Sm(0.50, 0.78, m) * Sm(0.02, 0.25, y));
    double sun = Math.Sqrt(Math.Pow(x - 1.08, 2) + Math.Pow((y - 0.575) * 1.3, 2));
    return c + new C(1.0, 0.62, 0.38) * (0.55 * Math.Exp(-sun * 5.5));
  }
  static C Land(double x, double y) {
    C c = Sky(x, y);
    double[] bas = { 0.60, 0.605, 0.612 }, amp = { 0.17, 0.27, 0.13 }, fr = { 2.3, 1.55, 3.4 };
    int[] tone = { 0x7a5f9c, 0x3d3562, 0x1a1a35 };
    for (int i = 0; i < 3; i++) {
      double env = i == 1 ? 0.25 + 0.75 * Math.Exp(-Math.Pow((x - 0.52) / 0.42, 2)) : i == 2 ? 0.15 + 0.85 * Sm(0.75, 1.6, x) : 0.75;
      double h = bas[i] - amp[i] * env * Ridge(x, i + 2.0, fr[i]);
      double below = y - h;
      // Gullies run down and outwards from the ridge.
      double run = x + (x - 0.52) * below * 1.6 + 0.05 * (Fbm(x * 14, y * 14, 4) - 0.5);
      double face = 0.75 * (Fbm(run * 24, y * 5 + i * 5, 6) - 0.5) + 0.6 * (Fbm(run * 7, y * 3 + i * 9, 3) - 0.5) + 0.7 * (Ridge(x + 0.012, i + 2.0, fr[i]) - Ridge(x - 0.012, i + 2.0, fr[i]));
      C r = new C(tone[i]) * (1 + 0.95 * face);
      r = r + new C(1.0, 0.55, 0.45) * (0.30 * Math.Max(0, face) * Math.Exp(-Math.Abs(x - 1.08) * 1.3));
      // Snow lies near the top, more of it on slopes that face the light.
      if (i == 1) r = C.Mix(r, new C(0xf0d6e6), 0.62 * Sm(0.0, 0.085, 0.085 - below) * Sm(-0.30, 0.55, face + 0.35 * (Fbm(x * 40, y * 40, 4) - 0.5)) * env);
      r = C.Mix(r, new C(0xc77fa8), 0.38 * Sm(0.02, 0.24, below) * (i < 2 ? 1 : 0.35));
      c = C.Mix(c, r, Cl(below / Px + 0.5));
    }
    return c;
  }
  static C Fjord(double x, double y) {
    const double H = 0.612;
    if (y < H) return Land(x, y);
    double d = y - H, w = Fbm(x * 5 / (0.25 + d), 40 * Math.Log(1 + d * 14) , 4) - 0.5;
    double ym = H - d * 1.02 - w * d * 0.16;
    // Ripples smear the reflection more the closer the water is.
    C c = new C(0, 0, 0);
    for (int i = 0; i < 12; i++) c = c + Land(x + w * d * 0.12, Math.Max(ym - (i / 11.0 - 0.5) * (0.006 + d * 0.16), 0)) * (1 / 12.0);
    c = C.Mix(c, new C(0x10163a), 0.22 + 0.62 * Sm(0.02, 0.42, d));
    c = c + new C(1, 0.72, 0.62) * (0.10 * Sm(0.16, 0.34, w) * (1 - Sm(0.1, 0.4, d)) + 0.16 * Math.Exp(-Math.Pow((x - 1.08) / (0.05 + d * 0.35), 2)) * Sm(-0.05, 0.2, w));
    return C.Mix(c, new C(0xf0b0b8), 0.55 * Math.Exp(-d * 260));
  }

  static void Rim(ref C c, double x, double y, double cx, double cy, double rad, double at, double span, C hot, C glow, C body, double side) {
    double dx = x - cx, dy = y - cy, r = Math.Sqrt(dx * dx + dy * dy), d = (rad - r) * side;
    double a = Math.Atan2(dy, dx) - at; a = Math.Atan2(Math.Sin(a), Math.Cos(a));
    double k = Math.Exp(-a * a / (span * span)), q = Math.Exp(-a * a / (span * span * 0.18));
    double inside = Cl(d / Px + 0.5);
    c = C.Mix(c, body * (0.4 + 0.6 * k), inside);
    if (d > 0) c = c + glow * (k * (0.75 * Math.Exp(-d * 22) + 0.35 * Math.Exp(-d * 6))) + hot * (k * Math.Exp(-d * 120) + 0.7 * q * Math.Exp(-d * 34));
    else c = c + glow * (0.10 * k * Math.Exp(d * 30));
  }
  static C Ember(double x, double y) {
    C c = new C(0.012, 0.010, 0.018) + new C(0.10, 0.03, 0.10) * Math.Exp(-(Math.Pow(x - 0.2, 2) + Math.Pow(y - 0.1, 2)) * 5);
    Rim(ref c, x, y, 1.75, -0.55, 1.22, 2.35, 0.55, new C(1.0, 0.80, 0.45), new C(0.95, 0.24, 0.05), new C(0.050, 0.012, 0.012), 1);
    Rim(ref c, x, y, 0.10, 1.95, 1.42, -1.05, 0.50, new C(0.75, 0.95, 1.0), new C(0.05, 0.34, 0.48), new C(0.006, 0.030, 0.045), 1);
    Rim(ref c, x, y, 1.62, 1.42, 0.72, -2.05, 0.42, new C(1.0, 0.72, 0.62), new C(0.62, 0.08, 0.24), new C(0.040, 0.008, 0.026), 1);
    return c;
  }

  static C Stone(double x, double y) {
    C c = C.Mix(new C(0x17191d), new C(0x0b0c0f), Sm(0, 1.2, x * 0.5 + y * 0.6));
    double[] b = { 0.10, 0.34, 0.56, 0.80 }; double[] lit = { 0.45, 1.0, 0.62, 0.80 }, at = { 1.25, 0.48, 1.12, 0.30 };
    for (int i = 0; i < 4; i++) {
      double p = 0.9 + i * 1.35, t = x * 0.95 + y * 0.32;
      double h = b[i] + 0.36 * (t - 0.75) * (i % 2 == 0 ? -0.75 : 0.62) + 0.085 * Math.Sin(t * 3.1 + p * 2);
      double s = 0.36 * 0.95 * (i % 2 == 0 ? -0.75 : 0.62) + 0.085 * 3.1 * 0.95 * Math.Cos(t * 3.1 + p * 2);
      double d = (y - h) / Math.Sqrt(1 + s * s);
      if (d < 0) c = c * (1 - 0.55 * Math.Exp(d * 14));
      double k = Math.Exp(-Math.Pow((x - at[i]) / 0.42, 2));
      C w = new C(0x121317) + new C(0.62, 0.60, 0.585) * (lit[i] * (0.62 * k + 0.10) * Math.Exp(-Math.Max(d, 0) * 8.5)) + new C(0.10, 0.11, 0.13) * (0.5 * Sm(0.05, 0.5, d));
      c = C.Mix(c, w, Cl(d / Px + 0.5));
    }
    return c;
  }

  static C Dune(double x, double y) {
    double qx = x + 0.30 * Math.Sin(y * 3.1 + 0.8) + 0.10 * Math.Sin(x * 4.0 + y * 2), qy = y + 0.20 * Math.Sin(x * 2.4 - 0.5) + 0.06 * Math.Cos(y * 5 + x * 3);
    double[,] g = { { 0.15, 0.10, 0.30 }, { 0.75, 0.30, 0.26 }, { 1.45, 0.12, 0.30 }, { 1.30, 0.62, 0.27 }, { 0.55, 0.85, 0.30 }, { 0.05, 0.70, 0.24 }, { 1.65, 1.00, 0.26 } };
    int[] col = { 0xf4d9b0, 0xe8663c, 0xf6c58a, 0x1f8f8b, 0x5b2a4a, 0x2fa79a, 0xf1d3a6 };
    C s = new C(0, 0, 0); double t = 0;
    for (int i = 0; i < 7; i++) { double w = Math.Exp(-(Math.Pow(qx - g[i, 0], 2) + Math.Pow(qy - g[i, 1], 2)) / (g[i, 2] * g[i, 2])) + 1e-6; w = Math.Pow(w, 1.25); s = s + new C(col[i]) * w; t += w; }
    return s * (1 / t);
  }

  public static void Draw(string name, string file, int w) {
    int h = (int)(w / A); Px = 1.0 / h; var px = new int[w * h];
    Parallel.For(0, h, j => { for (int i = 0; i < w; i++) {
      double x = (i + 0.5) / h, y = (j + 0.5) / h;
      C c = name == "waves" ? Waves(x, y) : name == "fjord" ? Fjord(x, y) : name == "ember" ? Ember(x, y) : name == "stone" ? Stone(x, y) : Dune(x, y);
      double n = (Hash(i, j) + Hash(j + 991, i) - 1) * 1.6;   // a little grain hides banding
      Func<double, int> b = v => (int)Math.Max(0, Math.Min(255, 255 * (v > 0.8 ? 0.8 + 0.2 * (1 - Math.Exp(-(v - 0.8) / 0.2)) : v) + n + 0.5));
      px[j * w + i] = 255 << 24 | b(c.r) << 16 | b(c.g) << 8 | b(c.b); } });
    using (var bmp = new Bitmap(w, h, PixelFormat.Format32bppRgb)) {
      var d = bmp.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.WriteOnly, PixelFormat.Format32bppRgb); Marshal.Copy(px, 0, d.Scan0, px.Length); bmp.UnlockBits(d);
      var p = new EncoderParameters(1); p.Param[0] = new EncoderParameter(Encoder.Quality, 88L);
      foreach (var e in ImageCodecInfo.GetImageEncoders()) if (e.MimeType == "image/jpeg") bmp.Save(file, e, p); } }
}
'@
New-Item -ItemType Directory -Force $Out | Out-Null
foreach ($n in 'waves', 'fjord', 'ember', 'stone', 'dune') { [Art]::Draw($n, "$Out\$n.jpg", $Width) }
Get-Item "$Out\*.jpg" | Select-Object Name, Length
