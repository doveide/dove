/* A file's first two bytes, read through three imports: the call to
   CreateFileW is what the patch tests type over. read_mark is exported
   so its start is known without analysis. */
#include <windows.h>

__declspec(dllexport) __declspec(noinline) int read_mark(const wchar_t *path)
{
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, 0, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, 0);
    if (file == INVALID_HANDLE_VALUE)
        return -1;
    unsigned char mark[2] = {0, 0};
    DWORD read = 0;
    ReadFile(file, mark, 2, &read, 0);
    CloseHandle(file);
    return read == 2 ? mark[0] | mark[1] << 8 : 0;
}

int start(void)
{
    return read_mark(L"input.txt");
}
