#define UNICODE
#define _UNICODE
#include <windows.h>
#include <bcrypt.h>
#include <shellapi.h>
#include <wchar.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>

#define UPDATER_PATH_CAP 2048
#define GRACEFUL_WAIT_MS 12000
#define SWAP_RETRIES     25
#define SWAP_SLEEP_MS    200
#define SHA256_SIZE      32
#define MAX_PAYLOAD_SIZE (128LL * 1024 * 1024)
#define STARTUP_WAIT_MS 45000

typedef struct {
    WCHAR path[UPDATER_PATH_CAP];
    WCHAR temporary[UPDATER_PATH_CAP];
    char id[33];
    char current[81];
    char target[81];
    char digest[65];
    char previousDigest[65];
    DWORD backupPid;
} UpdateTransaction;

static BOOL HashExecutable(LPCWSTR path, char output[65]) {
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE, NULL,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (file == INVALID_HANDLE_VALUE) return FALSE;
    BY_HANDLE_FILE_INFORMATION info;
    LARGE_INTEGER size;
    BCRYPT_ALG_HANDLE algorithm = NULL;
    BCRYPT_HASH_HANDLE hash = NULL;
    BOOL ok = FALSE;
    if (!GetFileInformationByHandle(file, &info) || (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) ||
        !GetFileSizeEx(file, &size) || size.QuadPart <= 0 || size.QuadPart > MAX_PAYLOAD_SIZE ||
        BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_SHA256_ALGORITHM, NULL, 0) < 0 ||
        BCryptCreateHash(algorithm, &hash, NULL, 0, NULL, 0, 0) < 0) goto done;
    BYTE buffer[64 * 1024], digest[SHA256_SIZE];
    LONGLONG remaining = size.QuadPart;
    while (remaining > 0) {
        DWORD count = remaining > (LONGLONG)sizeof(buffer) ? sizeof(buffer) : (DWORD)remaining, read = 0;
        if (!ReadFile(file, buffer, count, &read, NULL) || read != count ||
            BCryptHashData(hash, buffer, read, 0) < 0) goto done;
        remaining -= read;
    }
    if (BCryptFinishHash(hash, digest, sizeof(digest), 0) < 0) goto done;
    const char *hex = "0123456789abcdef";
    for (size_t i = 0; i < sizeof(digest); ++i) {
        output[2 * i] = hex[digest[i] >> 4];
        output[2 * i + 1] = hex[digest[i] & 15];
    }
    output[64] = '\0';
    ok = TRUE;
done:
    if (hash) BCryptDestroyHash(hash);
    if (algorithm) BCryptCloseAlgorithmProvider(algorithm, 0);
    CloseHandle(file);
    return ok;
}

static BOOL MatchesHash(LPCWSTR path, const char *expected) {
    char actual[65];
    return HashExecutable(path, actual) && _stricmp(actual, expected) == 0;
}

static BOOL CopyVersion(LPCWSTR source, char destination[81]) {
    if (!source || !source[0] || wcslen(source) > 80) return FALSE;
    size_t i = 0;
    for (; source[i]; ++i) {
        WCHAR c = source[i];
        if (!((c >= L'0' && c <= L'9') || (c >= L'a' && c <= L'z') ||
            (c >= L'A' && c <= L'Z') || c == L'.' || c == L'-' || c == L'+')) return FALSE;
        destination[i] = (char)c;
    }
    destination[i] = '\0';
    return TRUE;
}

// An interrupted transaction owns its backup until its outcome is known.
static BOOL TransactionMayStart(LPCWSTR path) {
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING,
        FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (file == INVALID_HANDLE_VALUE) return GetLastError() == ERROR_FILE_NOT_FOUND;
    char data[1025];
    DWORD size = 0;
    BOOL read = ReadFile(file, data, sizeof(data) - 1, &size, NULL);
    CloseHandle(file);
    if (!read || size == 0 || size == sizeof(data) - 1) return FALSE;
    data[size] = '\0';
    return strncmp(data, "phase=Completed\n", 16) == 0 ||
        strncmp(data, "phase=Failed\n", 13) == 0 ||
        strncmp(data, "phase=RolledBack\n", 17) == 0;
}

static BOOL InitializeTransaction(UpdateTransaction *transaction, LPCWSTR destination,
    LPCWSTR current, LPCWSTR target, LPCWSTR digest, LPCWSTR id, DWORD pid) {
    if (!CopyVersion(current, transaction->current) || !CopyVersion(target, transaction->target) ||
        !id || wcslen(id) != 32) return FALSE;
    for (size_t i = 0; i < 32; ++i) {
        WCHAR c = id[i];
        if (!((c >= L'0' && c <= L'9') || (c >= L'a' && c <= L'f'))) return FALSE;
        transaction->id[i] = (char)c;
    }
    transaction->id[32] = '\0';
    for (size_t i = 0; i < 64; ++i) transaction->digest[i] = (char)digest[i];
    transaction->digest[64] = '\0';
    transaction->backupPid = pid;
    return HashExecutable(destination, transaction->previousDigest) &&
        _snwprintf_s(transaction->path, _countof(transaction->path), _TRUNCATE,
        L"%ls.update-state", destination) >= 0 &&
        _snwprintf_s(transaction->temporary, _countof(transaction->temporary), _TRUNCATE,
        L"%ls.update-state.%lu.tmp", destination, pid) >= 0 && TransactionMayStart(transaction->path);
}

static BOOL RecordTransaction(const UpdateTransaction *transaction, const char *phase,
    const char *result, const char *error) {
    char data[1024];
    int length = _snprintf_s(data, sizeof(data), _TRUNCATE,
        "phase=%s\nid=%s\ncurrent=%s\ntarget=%s\nresult=%s\nerror=%s\nbackup_pid=%lu\nsha256=%s\nprevious_sha256=%s\n",
        phase, transaction->id, transaction->current, transaction->target, result, error,
        transaction->backupPid, transaction->digest, transaction->previousDigest);
    if (length <= 0) return FALSE;
    HANDLE file = CreateFileW(transaction->temporary, GENERIC_WRITE, 0, NULL, CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (file == INVALID_HANDLE_VALUE) return FALSE;
    DWORD written = 0;
    BOOL ok = WriteFile(file, data, (DWORD)length, &written, NULL) && written == (DWORD)length && FlushFileBuffers(file);
    CloseHandle(file);
    if (ok) ok = MoveFileExW(transaction->temporary, transaction->path,
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH);
    if (!ok) DeleteFileW(transaction->temporary);
    return ok;
}

typedef struct {
    DWORD pid;
    UINT message;
    WPARAM wparam;
} CloseEnumCtx;

static BOOL CALLBACK ClosePidWindowsProc(HWND hwnd, LPARAM lParam) {
    CloseEnumCtx *ctx = (CloseEnumCtx *)lParam;
    DWORD wpid = 0;
    GetWindowThreadProcessId(hwnd, &wpid);
    if (wpid == ctx->pid) {
        PostMessageW(hwnd, ctx->message, ctx->wparam, 0);
    }
    return TRUE;
}

static BOOL CloseAndWaitPid(DWORD pid, LPCWSTR exePath, BOOL updateRequest) {
    if (pid == 0) {
        return TRUE;
    }
    HANDLE hProc = OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!hProc) {
        return GetLastError() == ERROR_INVALID_PARAMETER;
    }
    WCHAR imagePath[UPDATER_PATH_CAP];
    DWORD len = UPDATER_PATH_CAP;
    DWORD wait = WaitForSingleObject(hProc, 0);
    if (wait == WAIT_TIMEOUT &&
        QueryFullProcessImageNameW(hProc, 0, imagePath, &len) &&
        CompareStringOrdinal(imagePath, -1, exePath, -1, TRUE) == CSTR_EQUAL) {
        UINT message = updateRequest ? RegisterWindowMessageW(L"OpenTaskbar.UpdateShutdown.v1") : WM_CLOSE;
        if (!message) { CloseHandle(hProc); return FALSE; }
        CloseEnumCtx ctx = {pid, message, updateRequest ? GetCurrentProcessId() : 0};
        EnumWindows(ClosePidWindowsProc, (LPARAM)&ctx);
        wait = WaitForSingleObject(hProc, GRACEFUL_WAIT_MS);
    } else if (wait == WAIT_TIMEOUT) {
        // A Settings process can exit before the image query completes.
        wait = WaitForSingleObject(hProc, 0);
    }
    CloseHandle(hProc);
    return wait == WAIT_OBJECT_0;
}

static int HexDigit(WCHAR digit) {
    if (digit >= L'0' && digit <= L'9') return digit - L'0';
    if (digit >= L'a' && digit <= L'f') return digit - L'a' + 10;
    if (digit >= L'A' && digit <= L'F') return digit - L'A' + 10;
    return -1;
}

static BOOL ParseDigest(LPCWSTR text, BYTE digest[SHA256_SIZE]) {
    if (!text || wcslen(text) != 2 * SHA256_SIZE) {
        return FALSE;
    }
    for (size_t i = 0; i < SHA256_SIZE; ++i) {
        int high = HexDigit(text[2 * i]);
        int low = HexDigit(text[2 * i + 1]);
        if (high < 0 || low < 0) {
            return FALSE;
        }
        digest[i] = (BYTE)((high << 4) | low);
    }
    return TRUE;
}

// Verify the exact bytes installed, including across the elevation boundary.
// The new file inherits the installation directory's security descriptor.
static BOOL StagePayload(HANDLE source, HANDLE output, const BYTE expected[SHA256_SIZE]) {
    LARGE_INTEGER len;
    if (!GetFileSizeEx(source, &len) || len.QuadPart < 2 || len.QuadPart > MAX_PAYLOAD_SIZE) {
        return FALSE;
    }
    BCRYPT_ALG_HANDLE algorithm = NULL;
    BCRYPT_HASH_HANDLE hash = NULL;
    BOOL ok = FALSE;
    if (BCryptOpenAlgorithmProvider(&algorithm, BCRYPT_SHA256_ALGORITHM, NULL, 0) < 0 ||
        BCryptCreateHash(algorithm, &hash, NULL, 0, NULL, 0, 0) < 0) {
        goto cleanup;
    }

    BYTE buffer[64 * 1024];
    BYTE digest[SHA256_SIZE];
    LONGLONG remaining = len.QuadPart;
    while (remaining > 0) {
        DWORD count = remaining > (LONGLONG)sizeof(buffer) ? sizeof(buffer) : (DWORD)remaining;
        DWORD read = 0, written = 0;
        if (!ReadFile(source, buffer, count, &read, NULL) || read != count ||
            (remaining == len.QuadPart && (buffer[0] != 'M' || buffer[1] != 'Z')) ||
            BCryptHashData(hash, buffer, read, 0) < 0 ||
            !WriteFile(output, buffer, read, &written, NULL) || written != read) {
            goto cleanup;
        }
        remaining -= read;
    }
    if (BCryptFinishHash(hash, digest, sizeof(digest), 0) >= 0 &&
        memcmp(digest, expected, sizeof(digest)) == 0) {
        // Ask Windows to validate the image before closing any app windows.
        HANDLE image = CreateFileMappingW(source, NULL, PAGE_READONLY | SEC_IMAGE_NO_EXECUTE, 0, 0, NULL);
        if (image) {
            CloseHandle(image);
            ok = FlushFileBuffers(output);
        }
    }

cleanup:
    if (hash) BCryptDestroyHash(hash);
    if (algorithm) BCryptCloseAlgorithmProvider(algorithm, 0);
    return ok;
}

static BOOL LaunchExecutable(LPCWSTR exePath) {
    WCHAR dir[UPDATER_PATH_CAP];
    if (wcsncpy_s(dir, UPDATER_PATH_CAP, exePath, _TRUNCATE) != 0) {
        return FALSE;
    }
    WCHAR *lastSlash = wcsrchr(dir, L'\\');
    if (lastSlash && lastSlash[1]) {
        lastSlash[1] = L'\0';
    }
    STARTUPINFOW si;
    PROCESS_INFORMATION pi;
    ZeroMemory(&si, sizeof(si));
    ZeroMemory(&pi, sizeof(pi));
    si.cb = sizeof(si);
    BOOL ok = CreateProcessW(
        exePath,
        NULL,
        NULL,
        NULL,
        FALSE,
        DETACHED_PROCESS | CREATE_DEFAULT_ERROR_MODE,
        NULL,
        lastSlash ? dir : NULL,
        &si,
        &pi
    );
    if (ok) {
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
    }
    return ok;
}

// Only the launched process receives this event. Its process handle binds the
// acknowledgement to the executable we just installed.
static BOOL LaunchForVerification(LPCWSTR exePath, HANDLE *ack, HANDLE *process, DWORD *pid) {
    SECURITY_ATTRIBUTES security = {sizeof(security), NULL, TRUE};
    HANDLE event = CreateEventW(&security, TRUE, FALSE, NULL);
    if (!event) return FALSE;
    SIZE_T size = 0;
    InitializeProcThreadAttributeList(NULL, 1, 0, &size);
    LPPROC_THREAD_ATTRIBUTE_LIST attributes = (LPPROC_THREAD_ATTRIBUTE_LIST)malloc(size);
    if (!attributes) { CloseHandle(event); return FALSE; }
    BOOL initialized = InitializeProcThreadAttributeList(attributes, 1, 0, &size);
    BOOL configured = initialized && UpdateProcThreadAttribute(attributes, 0,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &event, sizeof(event), NULL, NULL);
    WCHAR command[UPDATER_PATH_CAP + 80];
    WCHAR directory[UPDATER_PATH_CAP];
    BOOL haveDirectory = wcsncpy_s(directory, _countof(directory), exePath, _TRUNCATE) == 0;
    WCHAR *slash = haveDirectory ? wcsrchr(directory, L'\\') : NULL;
    if (slash) slash[1] = L'\0';
    BOOL formatted = _snwprintf_s(command, _countof(command), _TRUNCATE,
        L"\"%ls\" --update-ack=%llu", exePath, (unsigned long long)(ULONG_PTR)event) >= 0;
    STARTUPINFOEXW si;
    PROCESS_INFORMATION pi;
    ZeroMemory(&si, sizeof(si));
    ZeroMemory(&pi, sizeof(pi));
    si.StartupInfo.cb = sizeof(si);
    si.lpAttributeList = attributes;
    BOOL ok = configured && formatted && CreateProcessW(exePath, command, NULL, NULL, TRUE,
        EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS | CREATE_DEFAULT_ERROR_MODE,
        NULL, slash ? directory : NULL, &si.StartupInfo, &pi);
    if (initialized) DeleteProcThreadAttributeList(attributes);
    free(attributes);
    if (!ok) { CloseHandle(event); return FALSE; }
    CloseHandle(pi.hThread);
    *ack = event;
    *process = pi.hProcess;
    *pid = pi.dwProcessId;
    return TRUE;
}

static BOOL AwaitVerifiedStartup(LPCWSTR exePath, BOOL *safeToRestore) {
    HANDLE ack = NULL, process = NULL;
    DWORD pid = 0;
    *safeToRestore = TRUE;
    if (!LaunchForVerification(exePath, &ack, &process, &pid)) return FALSE;
    HANDLE waits[2] = {process, ack};
    DWORD result = WaitForMultipleObjects(2, waits, FALSE, STARTUP_WAIT_MS);
    BOOL verified = result == WAIT_OBJECT_0 + 1 && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
    if (!verified && WaitForSingleObject(process, 0) != WAIT_OBJECT_0) {
        CloseEnumCtx ctx = {pid, WM_CLOSE, 0};
        EnumWindows(ClosePidWindowsProc, (LPARAM)&ctx);
        *safeToRestore = WaitForSingleObject(process, GRACEFUL_WAIT_MS) == WAIT_OBJECT_0;
    }
    CloseHandle(process);
    CloseHandle(ack);
    return verified;
}

// A failed startup must not trigger the same automatic update on every launch.
// Publish the digest only after the temporary record has been flushed.
static BOOL RecordStartupFailure(LPCWSTR destination, LPCWSTR digest) {
    WCHAR path[UPDATER_PATH_CAP], temporary[UPDATER_PATH_CAP];
    if (_snwprintf_s(path, _countof(path), _TRUNCATE, L"%ls.update-failed", destination) < 0 ||
        _snwprintf_s(temporary, _countof(temporary), _TRUNCATE, L"%ls.update-failed.%lu",
            destination, GetCurrentProcessId()) < 0) return FALSE;
    char bytes[2 * SHA256_SIZE];
    for (size_t i = 0; i < sizeof(bytes); ++i) bytes[i] = (char)digest[i];
    HANDLE file = CreateFileW(temporary, GENERIC_WRITE, 0, NULL, CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL, NULL);
    if (file == INVALID_HANDLE_VALUE) return FALSE;
    DWORD written = 0;
    BOOL ok = WriteFile(file, bytes, sizeof(bytes), &written, NULL) &&
        written == sizeof(bytes) && FlushFileBuffers(file);
    CloseHandle(file);
    if (ok) ok = MoveFileExW(temporary, path, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH);
    if (!ok) DeleteFileW(temporary);
    return ok;
}

int WINAPI wWinMain(HINSTANCE hInstance, HINSTANCE hPrevInstance, LPWSTR lpCmdLine, int nCmdShow) {
    (void)hInstance;
    (void)hPrevInstance;
    (void)lpCmdLine;
    (void)nCmdShow;
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX);

    int argc = 0;
    LPWSTR *argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    if (!argv) {
        return 1;
    }

    DWORD dockPid = 0;
    DWORD settingsPid = 0;
    LPCWSTR srcPath = NULL;
    LPCWSTR dstPath = NULL;
    LPCWSTR sha256 = NULL;
    LPCWSTR currentVersion = NULL, targetVersion = NULL, transactionId = NULL;

    for (int i = 1; i < argc; i++) {
        if (wcsncmp(argv[i], L"--pid=", 6) == 0) {
            dockPid = (DWORD)wcstoul(argv[i] + 6, NULL, 10);
        } else if (wcsncmp(argv[i], L"--settings-pid=", 15) == 0) {
            settingsPid = (DWORD)wcstoul(argv[i] + 15, NULL, 10);
        } else if (wcsncmp(argv[i], L"--src=", 6) == 0) {
            srcPath = argv[i] + 6;
        } else if (wcsncmp(argv[i], L"--dst=", 6) == 0) {
            dstPath = argv[i] + 6;
        } else if (wcsncmp(argv[i], L"--sha256=", 9) == 0) {
            sha256 = argv[i] + 9;
        } else if (wcsncmp(argv[i], L"--current-version=", 18) == 0) {
            currentVersion = argv[i] + 18;
        } else if (wcsncmp(argv[i], L"--target-version=", 17) == 0) {
            targetVersion = argv[i] + 17;
        } else if (wcsncmp(argv[i], L"--transaction-id=", 17) == 0) {
            transactionId = argv[i] + 17;
        }
    }

    BYTE expected[SHA256_SIZE];
    if (!srcPath || !dstPath || !srcPath[0] || !dstPath[0] || !ParseDigest(sha256, expected)) {
        LocalFree(argv);
        return 2;
    }

    WCHAR bakPath[UPDATER_PATH_CAP], newPath[UPDATER_PATH_CAP], lockPath[UPDATER_PATH_CAP];
    unsigned long pid = GetCurrentProcessId();
    if (_snwprintf_s(bakPath, UPDATER_PATH_CAP, _TRUNCATE, L"%ls.bak.%lu", dstPath, pid) < 0 ||
        _snwprintf_s(newPath, UPDATER_PATH_CAP, _TRUNCATE, L"%ls.new.%lu", dstPath, pid) < 0 ||
        _snwprintf_s(lockPath, UPDATER_PATH_CAP, _TRUNCATE, L"%ls.update-lock", dstPath) < 0) {
        LocalFree(argv);
        return 4;
    }

    // Serialize all updaters for this destination, including Settings and the watcher.
    HANDLE lock = CreateFileW(lockPath, GENERIC_WRITE, 0, NULL, CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_DELETE_ON_CLOSE, NULL);
    if (lock == INVALID_HANDLE_VALUE) {
        LocalFree(argv);
        return 4;
    }

    UpdateTransaction transaction = {0};
    if (!InitializeTransaction(&transaction, dstPath, currentVersion, targetVersion, sha256, transactionId, pid) ||
        !RecordTransaction(&transaction, "Verifying", "pending", "none")) {
        CloseHandle(lock);
        LocalFree(argv);
        return 9;
    }

    int result = 3;
    BOOL staged = FALSE;
    BOOL dockClosed = FALSE;
    BOOL rolledBack = FALSE;
    HANDLE source = CreateFileW(srcPath, GENERIC_READ | DELETE, FILE_SHARE_READ, NULL,
        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, NULL);
    if (source == INVALID_HANDLE_VALUE) {
        goto cleanup;
    }
    // Preserve any recovery backup left by a previous failed transaction.
    if (GetFileAttributesW(bakPath) != INVALID_FILE_ATTRIBUTES || GetLastError() != ERROR_FILE_NOT_FOUND) {
        result = 4;
        goto cleanup;
    }
    HANDLE output = CreateFileW(newPath, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (output == INVALID_HANDLE_VALUE) {
        goto cleanup;
    }
    staged = TRUE;
    BOOL verified = StagePayload(source, output, expected);
    CloseHandle(output);
    if (!verified) {
        goto cleanup;
    }

    // Close the dock first: its shutdown path also closes spawned Settings
    // windows. If Settings still refuses to exit afterwards, the dock has
    // already been closed, so cleanup must relaunch the installed binary.
    // A hung dock or PID mismatch aborts installation.
    if (!RecordTransaction(&transaction, "AwaitingShutdown", "pending", "none")) goto cleanup;
    if (!CloseAndWaitPid(dockPid, dstPath, TRUE)) {
        result = 7;
        goto cleanup;
    }
    dockClosed = dockPid != 0;
    if (!CloseAndWaitPid(settingsPid, dstPath, FALSE)) {
        result = 7;
        goto cleanup;
    }
    dockClosed = dockClosed || settingsPid != 0;

    result = 5;
    if (!RecordTransaction(&transaction, "Installing", "pending", "none")) goto cleanup;
    for (int attempt = 0; attempt < SWAP_RETRIES; attempt++) {
        if (ReplaceFileW(dstPath, newPath, bakPath, 0, NULL, NULL)) {
            staged = FALSE;
            BOOL safeToRestore = FALSE;
            BOOL recorded = RecordTransaction(&transaction, "VerifyingStartup", "pending", "none");
            safeToRestore = TRUE;
            if (recorded && AwaitVerifiedStartup(dstPath, &safeToRestore)) {
                if (!RecordTransaction(&transaction, "Completed", "success", "none")) {
                    result = 8; // The new process is running; retain the backup.
                    goto cleanup;
                }
                DeleteFileW(bakPath);
                WCHAR failedPath[UPDATER_PATH_CAP];
                if (_snwprintf_s(failedPath, _countof(failedPath), _TRUNCATE,
                    L"%ls.update-failed", dstPath) >= 0) DeleteFileW(failedPath);
                result = 0;
                goto cleanup;
            }
            // The digest identifies the failed payload without storing paths or credentials.
            RecordStartupFailure(dstPath, sha256);
            RecordTransaction(&transaction, "RollingBack", "pending", "startup_failed");
            if (!safeToRestore) {
                // The new process may still own the image. Preserve the backup
                // for recovery rather than overwriting a running executable.
                result = 8;
                goto cleanup;
            }
            result = 6;
            if (!MatchesHash(bakPath, transaction.previousDigest) ||
                !MoveFileExW(bakPath, dstPath, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
                result = 8;
                goto cleanup;
            }
            rolledBack = TRUE;
            break;
        }
        DWORD error = GetLastError();
        if (error == ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) {
            // ReplaceFile can move the original to the backup before reporting failure.
            if (!MatchesHash(bakPath, transaction.previousDigest) ||
                !MoveFileExW(bakPath, dstPath, MOVEFILE_WRITE_THROUGH)) {
                result = 8;
                goto cleanup;
            }
            rolledBack = TRUE;
            break;
        }
        if (error != ERROR_SHARING_VIOLATION && error != ERROR_LOCK_VIOLATION &&
            error != ERROR_ACCESS_DENIED && error != ERROR_USER_MAPPED_FILE) {
            break;
        }
        Sleep(SWAP_SLEEP_MS);
    }

cleanup:
    // Every failure after the dock was closed must leave the user with a
    // runnable app. On an uncertain swap (8), first try to put the preserved
    // original back; launch only a destination we can identify.
    if (result == 8 && dockClosed &&
        GetFileAttributesW(dstPath) == INVALID_FILE_ATTRIBUTES &&
        MatchesHash(bakPath, transaction.previousDigest) &&
        MoveFileExW(bakPath, dstPath, MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        result = 6;
        rolledBack = TRUE;
    }
    if (result != 0 && result != 8 && dockClosed && !LaunchExecutable(dstPath)) {
        result = 6;
    }
    if (result != 0 && result != 8) {
        RecordTransaction(&transaction, rolledBack ? "RolledBack" : "Failed", "failure",
            rolledBack ? "startup_failed" : result == 7 ? "shutdown_failed" : "installation_failed");
    }
    if (staged) {
        DeleteFileW(newPath);
    }
    if (source != INVALID_HANDLE_VALUE) {
        if (result == 0) {
            FILE_DISPOSITION_INFO disposition = {TRUE};
            SetFileInformationByHandle(source, FileDispositionInfo, &disposition, sizeof(disposition));
        }
        CloseHandle(source);
    }
    CloseHandle(lock);
    LocalFree(argv);
    return result;
}
