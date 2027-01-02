// Native macOS test module. No interpreter or additional sandbox grants.
#include <CommonCrypto/CommonDigest.h>
#include <errno.h>
#include <limits.h>
#include <mach/mach.h>
#include <poll.h>
#include <servers/bootstrap.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static void probe(int client) {
    pid_t pid;
    char *argv[] = {"/bin/sh", "-c", "exit 0", NULL};
    char *env[] = {NULL};
    int exec_error = posix_spawn(&pid, argv[0], NULL, NULL, argv, env);
    if (!exec_error) waitpid(pid, NULL, 0);

    mach_port_t service;
    int mach_error = bootstrap_look_up(bootstrap_port, "com.apple.system.logger", &service);
    if (!mach_error) mach_port_deallocate(mach_task_self(), service);

    char path[PATH_MAX];
    snprintf(path, sizeof path, "%s/probe-input", getenv("HOME"));
    FILE *input = fopen(path, "r");
    int home_error = input ? 0 : errno;
    if (input) {
        if (fgetc(input) == EOF && ferror(input)) home_error = errno;
        fclose(input);
    }

    snprintf(path, sizeof path, "%s/output", getenv("A24_DATA_DIR"));
    FILE *output = fopen(path, "w");
    int data_error = output ? 0 : errno;
    if (output) {
        if (fputs("ok", output) == EOF) data_error = errno;
        if (fclose(output)) data_error = errno;
    }

    char body[160];
    int len = snprintf(body, sizeof body, "{\"exec\":%d,\"mach\":%d,\"home\":%d,\"data\":%d}",
                       exec_error, mach_error, home_error, data_error);
    dprintf(client, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                    "Content-Length: %d\r\nConnection: close\r\n\r\n%s", len, body);
}

int main(void) {
    // The installer seals the manifest after compiling the fixture.
    FILE *manifest = fopen("domain-os.yml", "r");
    if (!manifest) return 1;
    char buf[4096], digest[65];
    unsigned char hash[CC_SHA256_DIGEST_LENGTH];
    size_t len = fread(buf, 1, sizeof buf, manifest);
    if (!feof(manifest)) return 1;
    fclose(manifest);
    CC_SHA256(buf, (CC_LONG)len, hash);
    for (int i = 0; i < sizeof hash; i++) sprintf(digest + 2*i, "%02x", hash[i]);

    int cb = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    strlcpy(addr.sun_path, getenv("A24_CALLBACK_SOCK"), sizeof addr.sun_path);
    if (connect(cb, (struct sockaddr *)&addr, sizeof addr)) return 1;
    dprintf(cb, "{\"jsonrpc\":\"2.0\",\"id\":\"1\",\"method\":\"initialize\",\"params\":{"
                "\"protocol_versions\":{\"min\":1,\"max\":1000},\"module\":\"probe\","
                "\"manifest_digest\":\"sha256:%s\",\"auth_token\":\"%s\",\"capabilities\":[]}}\n",
            digest, getenv("A24_HANDSHAKE_TOKEN"));

    // The test host can exit while accept would otherwise block forever.
    struct pollfd fds[] = {{cb, POLLIN, 0}, {atoi(getenv("A24_LISTEN_FD")), POLLIN, 0}};
    while (poll(fds, 2, -1) > 0) {
        if (fds[0].revents && read(cb, buf, sizeof buf) <= 0) return 0;
        if (!(fds[1].revents & POLLIN)) continue;
        int client = accept(fds[1].fd, NULL, NULL);
        if (client < 0) return 1;
        FILE *request = fdopen(client, "r");
        if (!request || !fgets(buf, sizeof buf, request)) return 1;
        int run = strstr(buf, "POST /api/v1/probe/run ") == buf;
        while (fgets(buf, sizeof buf, request) && strcmp(buf, "\r\n")) {}
        if (run) probe(client);
        else dprintf(client, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        fclose(request);
    }
}
