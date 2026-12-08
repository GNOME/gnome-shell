// lnome-dialogs: the session's system dialogs (see dialogs.h). Started at login with --service;
// a second invocation forwards its command line to the running one:
//   lnome-dialogs --end-session log-out|restart|power-off   (quick settings → Power)
//   lnome-dialogs --demo polkit|log-out|restart|power-off   (looks only; never acts)
// LNOME_DIALOGS_NO_SERVICES=1 skips the polkit agent and org.gnome.SessionManager (tests).
// LNOME_DIALOGS_APP_ID overrides the app id (tests next to a running service).
#include "dialogs.h"

#include <string.h>

GtkApplication *dialogs_app;

static gboolean parse_kind(const char *s, EndKind *kind) {
	if (!strcmp(s, "log-out") || !strcmp(s, "logout"))
		*kind = END_LOGOUT;
	else if (!strcmp(s, "restart") || !strcmp(s, "reboot"))
		*kind = END_RESTART;
	else if (!strcmp(s, "power-off") || !strcmp(s, "poweroff") || !strcmp(s, "shutdown"))
		*kind = END_POWEROFF;
	else
		return FALSE;
	return TRUE;
}

static int on_command_line(GApplication *app, GApplicationCommandLine *cl, gpointer _) {
	int argc;
	char **argv = g_application_command_line_get_arguments(cl, &argc);
	int status = 0;
	for (int i = 1; i < argc && !status; i++) {
		EndKind kind;
		if (!strcmp(argv[i], "--service")) {
			continue;
		} else if (!strcmp(argv[i], "--end-session") && i + 1 < argc && parse_kind(argv[i + 1], &kind)) {
			end_session_show(kind, FALSE);
			i++;
		} else if (!strcmp(argv[i], "--demo") && i + 1 < argc) {
			if (!strcmp(argv[i + 1], "polkit"))
				polkit_demo();
			else if (parse_kind(argv[i + 1], &kind))
				end_session_show(kind, TRUE);
			else
				status = 2;
			i++;
		} else {
			status = 2;
		}
	}
	if (status)
		g_application_command_line_printerr(cl,
			"usage: lnome-dialogs [--service] [--end-session log-out|restart|power-off]\n"
			"                     [--demo polkit|log-out|restart|power-off]\n");
	g_strfreev(argv);
	return status;
}

static void on_startup(GApplication *app, gpointer _) {
	ui_init();
	g_application_hold(app); // a session service: stays until logout
	if (!g_getenv("LNOME_DIALOGS_NO_SERVICES")) {
		polkit_agent_start();
		session_manager_start();
	}
}

int main(int argc, char **argv) {
	// The GL renderer stalls new windows on NVIDIA (Debian 12); dialogs should be instant.
	g_setenv("GSK_RENDERER", "cairo", FALSE);
	const char *id = g_getenv("LNOME_DIALOGS_APP_ID");
	dialogs_app = gtk_application_new(id && *id ? id : "dev.lnome.Dialogs", G_APPLICATION_HANDLES_COMMAND_LINE);
	g_signal_connect(dialogs_app, "startup", G_CALLBACK(on_startup), NULL);
	g_signal_connect(dialogs_app, "command-line", G_CALLBACK(on_command_line), NULL);
	int status = g_application_run(G_APPLICATION(dialogs_app), argc, argv);
	g_object_unref(dialogs_app);
	return status;
}
