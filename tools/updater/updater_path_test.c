#define wmain updater_wmain_unused
#include "updater.c"
#undef wmain

#include <stdio.h>

static int failures = 0;

static void check(BOOL cond, const char *label) {
    if (!cond) {
        fprintf(stderr, "FAIL: %s\n", label);
        failures++;
    } else {
        printf("PASS: %s\n", label);
    }
}

static BOOL make_temp_dir(WCHAR out[UPDATER_PATH_CAP]) {
    WCHAR base[MAX_PATH];
    DWORD n = GetTempPathW(_countof(base), base);
    if (!n || n >= _countof(base)) return FALSE;
    DWORD pid = GetCurrentProcessId();
    DWORD tick = GetTickCount();
    swprintf(out, UPDATER_PATH_CAP, L"%sopentaskbar-updater-test-%lu-%lu", base, pid, tick);
    return CreateDirectoryW(out, NULL);
}

static BOOL write_file(LPCWSTR path, const char *content) {
    HANDLE h = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    if (h == INVALID_HANDLE_VALUE) return FALSE;
    DWORD written = 0;
    BOOL ok = WriteFile(h, content, (DWORD)strlen(content), &written, NULL) && written == strlen(content);
    CloseHandle(h);
    return ok;
}

static BOOL run_cmd_quiet(LPCWSTR cmd) {
    WCHAR mutable_cmd[UPDATER_PATH_CAP];
    wcsncpy_s(mutable_cmd, _countof(mutable_cmd), cmd, _TRUNCATE);
    STARTUPINFOW si;
    PROCESS_INFORMATION pi;
    ZeroMemory(&si, sizeof(si));
    ZeroMemory(&pi, sizeof(pi));
    si.cb = sizeof(si);
    if (!CreateProcessW(NULL, mutable_cmd, NULL, NULL, FALSE, CREATE_NO_WINDOW, NULL, NULL, &si, &pi)) {
        return FALSE;
    }
    WaitForSingleObject(pi.hProcess, 5000);
    DWORD code = 1;
    GetExitCodeProcess(pi.hProcess, &code);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return code == 0;
}

int main(void) {
    WCHAR dir[UPDATER_PATH_CAP];
    WCHAR sub[UPDATER_PATH_CAP];
    WCHAR junction[UPDATER_PATH_CAP];
    WCHAR target_file[UPDATER_PATH_CAP];
    WCHAR via_junction[UPDATER_PATH_CAP];
    WCHAR traversal[UPDATER_PATH_CAP];
    WCHAR ads[UPDATER_PATH_CAP];
    WCHAR reserved[UPDATER_PATH_CAP];
    WCHAR cmd[UPDATER_PATH_CAP];

    check(make_temp_dir(dir), "create temp directory");
    swprintf(sub, _countof(sub), L"%s\\real", dir);
    swprintf(junction, _countof(junction), L"%s\\junc", dir);
    swprintf(target_file, _countof(target_file), L"%s\\app.exe", sub);
    swprintf(via_junction, _countof(via_junction), L"%s\\app.exe", junction);
    swprintf(traversal, _countof(traversal), L"%s\\real\\..\\real\\app.exe", dir);
    swprintf(ads, _countof(ads), L"%s\\app.exe:stream", sub);
    swprintf(reserved, _countof(reserved), L"%s\\CON.exe", sub);

    check(CreateDirectoryW(sub, NULL), "create real subdirectory");
    check(write_file(target_file, "ok"), "create target file");

    // Direct valid path must open and bind final path to the handle.
    HANDLE direct = OpenValidatedPath(target_file, GENERIC_READ, FILE_SHARE_READ,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, L"app.exe", TRUE);
    check(direct != INVALID_HANDLE_VALUE, "OpenValidatedPath accepts canonical file");
    if (direct != INVALID_HANDLE_VALUE) {
        check(HandleFinalPathIs(direct, target_file), "opened handle final path equals canonical path");
        CloseHandle(direct);
    }

    // Syntax rejections.
    check(OpenValidatedPath(traversal, GENERIC_READ, FILE_SHARE_READ,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, L"app.exe", TRUE) == INVALID_HANDLE_VALUE,
        "reject traversal path");
    check(OpenValidatedPath(ads, GENERIC_READ, FILE_SHARE_READ,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL, FALSE) == INVALID_HANDLE_VALUE,
        "reject alternate data stream");
    check(OpenValidatedPath(reserved, GENERIC_READ, FILE_SHARE_READ,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL, TRUE) == INVALID_HANDLE_VALUE,
        "reject reserved device name");
    check(OpenValidatedPath(L"relative\\app.exe", GENERIC_READ, FILE_SHARE_READ,
        OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, L"app.exe", TRUE) == INVALID_HANDLE_VALUE,
        "reject relative path");

    // Directory junction ancestor must be rejected (no reparse-point redirection).
    swprintf(cmd, _countof(cmd), L"cmd.exe /c mklink /J \"%s\" \"%s\"", junction, sub);
    BOOL made_junction = run_cmd_quiet(cmd);
    check(made_junction, "create directory junction fixture");
    if (made_junction) {
        HANDLE redirected = OpenValidatedPath(via_junction, GENERIC_READ, FILE_SHARE_READ,
            OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, L"app.exe", TRUE);
        check(redirected == INVALID_HANDLE_VALUE, "reject file accessed through junction ancestor");
        if (redirected != INVALID_HANDLE_VALUE) CloseHandle(redirected);
        // HandleFinalPathIs must reject a real handle checked against the junction path.
        HANDLE real_h = CreateFileW(target_file, GENERIC_READ, FILE_SHARE_READ,
            NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        if (real_h != INVALID_HANDLE_VALUE) {
            check(!HandleFinalPathIs(real_h, via_junction), "HandleFinalPathIs rejects mismatched path");
            CloseHandle(real_h);
        }
        RemoveDirectoryW(junction);
    }

    DeleteFileW(target_file);
    RemoveDirectoryW(sub);
    RemoveDirectoryW(dir);
    return failures == 0 ? 0 : 1;
}
