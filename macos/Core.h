#ifndef SEARCH_AGENT_CORE_H
#define SEARCH_AGENT_CORE_H
#include <stdbool.h>

// Input pointers are borrowed for the call. Event JSON is borrowed until the
// receiver returns. Only the strings returned by sa_query need sa_free.
typedef void (*SAReceiver)(const char *);
char *sa_query(const char *command, const char *value, const char *other);
void sa_free(char *value);
void *sa_start(const char *support, SAReceiver receiver);
bool sa_post(void *handle, const char *json);
bool sa_stop(void *handle);
#endif
