// The look shared by lnome's dialogs (lnome-askpass, lnome-dialogs): a dark rounded card like the
// quick settings panel, plain-language title, pill buttons with a blue default. Windows using it
// get the CSS class "lnome-dialog"; niri's window rule (config.kdl) floats, centres and rounds
// them and keeps them out of screenshots.
#pragma once

static const char LNOME_DIALOG_CSS[] =
	"window.lnome-dialog { background: #242428; color: #f0f0f5; border-radius: 18px; }"
	".lnome-dialog .card { padding: 26px 24px 20px 24px; }"
	".lnome-dialog .icon { color: #f0f0f5; margin-bottom: 4px; }"
	".lnome-dialog .title { font-size: 17px; font-weight: 700; }"
	".lnome-dialog .body { color: alpha(#f0f0f5, 0.85); }"
	".lnome-dialog .detail { color: alpha(#f0f0f5, 0.55); font-size: 12px; font-family: monospace; }"
	".lnome-dialog .error { color: #ff7b63; font-weight: 600; }"
	".lnome-dialog .info { color: alpha(#f0f0f5, 0.75); }"
	".lnome-dialog .name { font-weight: 600; }"
	".lnome-dialog .avatar { border-radius: 999px; background: alpha(white, 0.10); }"
	".lnome-dialog .apps { background: alpha(white, 0.06); border-radius: 12px; padding: 6px 4px; }"
	".lnome-dialog .app-row { padding: 6px 10px; }"
	".lnome-dialog .app-name { font-weight: 600; }"
	".lnome-dialog .app-reason { color: alpha(#f0f0f5, 0.65); font-size: 12px; }"
	".lnome-dialog entry, .lnome-dialog passwordentry { background: alpha(white, 0.08); color: #f0f0f5;"
	"  border: none; border-radius: 10px; min-height: 40px; padding: 0 12px; box-shadow: none; outline: none; }"
	".lnome-dialog entry:focus-within, .lnome-dialog passwordentry:focus-within {"
	"  box-shadow: inset 0 0 0 2px #3584e4; }"
	".lnome-dialog dropdown > button { min-height: 32px; border-radius: 10px; }"
	".lnome-dialog button { background: alpha(white, 0.10); color: #f0f0f5; border: none; border-radius: 999px;"
	"  min-height: 40px; font-weight: 600; box-shadow: none; outline: none; }"
	".lnome-dialog button:hover { background: alpha(white, 0.16); }"
	".lnome-dialog button:disabled { color: alpha(#f0f0f5, 0.4); }"
	".lnome-dialog button:focus-visible { box-shadow: inset 0 0 0 2px alpha(#3584e4, 0.8); }"
	".lnome-dialog button.suggested-action { background: #3584e4; color: white; }"
	".lnome-dialog button.suggested-action:hover { background: #4a92e8; }"
	".lnome-dialog button.destructive-action { background: #c01c28; color: white; }"
	".lnome-dialog button.destructive-action:hover { background: #d12e3a; }";
