#include <sqlite3.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(void) {
    const char *profile = getenv("VIDEODOCK_DATA_DIR");
    char path[4096];
    if (!profile)
        return 2;
    if (getenv("VIDEODOCK_FIXTURE_HOLD_BEFORE_MIGRATION"))
        for (;;) pause();
    int length = snprintf(path, sizeof(path), "%s/state.sqlite", profile);
    if (length < 0 || length >= (int)sizeof(path))
        return 2;
    sqlite3 *database = NULL;
    if (sqlite3_open_v2(path, &database, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK) {
        sqlite3_close(database);
        return 3;
    }
    int result = sqlite3_exec(database,
        "CREATE TABLE fixture_migration(value TEXT NOT NULL);"
        "INSERT INTO fixture_migration VALUES('committed migration');",
        NULL, NULL, NULL);
    sqlite3_close(database);
    return result == SQLITE_OK ? 1 : 4;
}
