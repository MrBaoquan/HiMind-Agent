param([int]$ProcessId, [string]$AccessibleName, [switch]$InvokeTarget)
$ErrorActionPreference='Stop'
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$process=Get-Process -Id $ProcessId
$root=[System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
if (!$root) { throw "No UIA window for process $ProcessId" }
$matches=$root.FindAll([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.Condition]::TrueCondition)
$rows=foreach($match in $matches) {
  try {
    $info=$match.Current
    if (!$info.Name -or ($AccessibleName -and $info.Name -ne $AccessibleName)) { continue }
    if ($InvokeTarget) {
      $pattern=$null
      if (!$match.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern,[ref]$pattern)) { continue }
      $pattern.Invoke()
    }
    [pscustomobject]@{name=$info.Name;control=$info.ControlType.ProgrammaticName;accessible_id=$info.AutomationId;rect=$info.BoundingRectangle.ToString();enabled=$info.IsEnabled;offscreen=$info.IsOffscreen}
    if($InvokeTarget) { break }
  } catch { if ($InvokeTarget) { throw } }
}
$rows | ConvertTo-Json -Depth 4
