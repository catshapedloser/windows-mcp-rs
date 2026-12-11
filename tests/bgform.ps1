param([string]$Out)
Add-Type -Name D -Namespace P -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(System.IntPtr v);'; [P.D]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @'
using System; using System.Windows.Forms; using System.Drawing;
public class NoActForm : Form {
  protected override bool ShowWithoutActivation { get { return true; } }
  public TextBox Box; public Button Btn; public CheckBox Chk;
  public NoActForm() {
    Text = "BG-TEST"; TopMost = true; StartPosition = FormStartPosition.Manual;
    Location = new Point(1950, 1050); Size = new Size(700, 400); Font = new Font("Segoe UI", 14);
    Box = new TextBox { Location = new Point(20, 20), Width = 600, AccessibleName = "BGBox" };
    Btn = new Button { Location = new Point(20, 90), Size = new Size(250, 60), Text = "BGButton" };
    Chk = new CheckBox { Location = new Point(20, 180), Size = new Size(250, 50), Text = "BGCheck" };
    Btn.Click += (s, e) => { Text = "BG-TEST clicked"; };
    Controls.Add(Box); Controls.Add(Btn); Controls.Add(Chk);
  }
}
'@
$f = New-Object NoActForm
$f.add_Shown({
  $c = { param($ctl) $p = $ctl.PointToScreen([Drawing.Point]::new([int]($ctl.Width/2), [int]($ctl.Height/2))); "$($p.X),$($p.Y)" }
  "box=$(& $c $f.Box)`nbtn=$(& $c $f.Btn)`nchk=$(& $c $f.Chk)" | Set-Content $Out
})
$t = New-Object Windows.Forms.Timer; $t.Interval = 300
$t.add_Tick({ "title=$($f.Text)`nbox=$($f.Box.Text)`nchk=$($f.Chk.Checked)" | Set-Content "$Out.state" })
$t.Start()
[Windows.Forms.Application]::Run($f)
