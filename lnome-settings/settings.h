// lnome-settings: the settings model.
//
// Every option lnome has is one row in the table in settings.c (group, key, type, default,
// range, label). The table drives both the settings window and what gets applied, so adding a
// feature means adding a row and, if the compositor needs it, a line in the KDL generator.
//
// Storage: ~/.config/lnome/settings.ini (GKeyFile). Who reads it:
//   - niri, through ~/.config/lnome/settings.kdl, generated from it (config.kdl includes that
//     file at its end, so these values win; niri live-reloads it);
//   - lnome-shell (dock, top bar), which watches the .ini;
//   - swayidle, started as `lnome-settings --run-idle`, which turns [idle] into its arguments.
#pragma once

#include <glib.h>

typedef enum {
	OPT_BOOL,
	OPT_INT,
	OPT_DOUBLE,
	OPT_COLOR,  // "#rrggbb" or "#rrggbbaa"
	OPT_CHOICE, // one of `choices`
} OptType;

typedef struct {
	const char *group;
	const char *key;
	OptType type;
	const char *def; // default, as text
	double min, max, step;
	const char *label;
	const char *subtitle; // may be NULL
	const char *unit;     // shown after numbers, may be NULL
	const char *section;  // heading of the box it's shown in
	const char *depends;  // "group.key" of a bool that must be on for this row to be usable
	// OPT_CHOICE: "id=Label|id=Label|…". A label with a '%' is a strftime format, shown
	// formatted with the current time (date formats show today's date).
	const char *choices;
} Option;

// OPT_CHOICE: the ids and labels (g_strfreev both).
void settings_choices(const Option *o, char ***ids, char ***labels);

extern const Option OPTIONS[];
extern const size_t N_OPTIONS;

// Page of each group in the window.
typedef struct {
	const char *group;
	const char *title;
	const char *icon;
} Page;

extern const Page PAGES[];
extern const size_t N_PAGES;

const Option *settings_find(const char *group, const char *key);

// The loaded values (defaults filled in).
GKeyFile *settings_load(void);
gboolean settings_get_bool(GKeyFile *kf, const char *group, const char *key);
int settings_get_int(GKeyFile *kf, const char *group, const char *key);
double settings_get_double(GKeyFile *kf, const char *group, const char *key);
char *settings_get_string(GKeyFile *kf, const char *group, const char *key);

// Writes settings.ini and settings.kdl. Returns FALSE and sets *err on failure.
gboolean settings_save(GKeyFile *kf, GError **err);
gboolean settings_write_kdl(GKeyFile *kf, GError **err);
char *settings_generate_kdl(GKeyFile *kf);

char *settings_dir(void);

// [idle] → swayidle's argv (NULL-terminated, g_strfreev it).
char **settings_idle_argv(GKeyFile *kf);
