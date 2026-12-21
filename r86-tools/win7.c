/* The Windows 7 helper needs to send pointer input to elevated windows.
 * Keep newer Win32 entry points out of the Windows 95 import table. */
#define COBJMACROS
#include <windows.h>
#include <initguid.h>
#include <taskschd.h>
#include "r86-tool.h"

int win7_admin(void)
{
    HMODULE shell = LoadLibraryA("shell32.dll");
    BOOL (WINAPI *check)(void);
    BOOL admin;
    if (!shell) return 0;
    check = (void *)GetProcAddress(shell, "IsUserAnAdmin");
    admin = check && check();
    FreeLibrary(shell);
    return admin;
}

/* Run in the interactive administrator's session without storing credentials.
 * The helper mutex prevents duplicate instances within a session. */
static const char xml_start[] =
    "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">"
    "<RegistrationInfo><Description>r86 guest mouse, display and shared drive</Description></RegistrationInfo>"
    "<Triggers><LogonTrigger/></Triggers>"
    "<Principals><Principal id=\"User\"><GroupId>S-1-5-32-544</GroupId>"
    "<RunLevel>HighestAvailable</RunLevel></Principal></Principals>"
    "<Settings><MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>"
    "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"
    "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"
    "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"
    "<Priority>0</Priority></Settings>"
    "<Actions Context=\"User\"><Exec><Command><![CDATA[";
static const char xml_end[] =
    "]]></Command>"
    "<Arguments>autorun</Arguments></Exec></Actions></Task>";

DWORD win7_logon(enum logon_action action, const char *exe)
{
    HMODULE ole = LoadLibraryA("ole32.dll"), automation = LoadLibraryA("oleaut32.dll");
    __typeof__(&CoInitialize) init;
    __typeof__(&CoUninitialize) uninit;
    __typeof__(&CoCreateInstance) create;
    __typeof__(&SysAllocString) alloc;
    __typeof__(&SysFreeString) release;
    ITaskService *service = NULL;
    ITaskFolder *folder = NULL;
    IRegisteredTask *task = NULL;
    VARIANT empty = {0};
    BSTR root, name;
    HRESULT hr = HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
    if (!ole || !automation) goto done;
    init = (void *)GetProcAddress(ole, "CoInitialize");
    uninit = (void *)GetProcAddress(ole, "CoUninitialize");
    create = (void *)GetProcAddress(ole, "CoCreateInstance");
    alloc = (void *)GetProcAddress(automation, "SysAllocString");
    release = (void *)GetProcAddress(automation, "SysFreeString");
    if (!init || !uninit || !create || !alloc || !release) goto done;
    hr = init(NULL);
    if (FAILED(hr)) goto done;
    root = alloc(L"\\");
    name = alloc(L"r86 Guest Tools");
    hr = root && name ? create(&CLSID_TaskScheduler, NULL, CLSCTX_INPROC_SERVER,
                               &IID_ITaskService, (void **)&service) : E_OUTOFMEMORY;
    if (SUCCEEDED(hr)) hr = ITaskService_Connect(service, empty, empty, empty, empty);
    if (SUCCEEDED(hr)) hr = ITaskService_GetFolder(service, root, &folder);
    if (SUCCEEDED(hr)) {
        if (action == LOGON_DISABLE) {
            hr = ITaskFolder_DeleteTask(folder, name, 0);
            if (hr == HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)) hr = S_OK;
        } else if (action == LOGON_QUERY) {
            hr = ITaskFolder_GetTask(folder, name, &task);
        } else {
            char xml[sizeof xml_start + MAX_PATH + sizeof xml_end];
            WCHAR wide[sizeof xml];
            BSTR data;
            lstrcpyA(xml, xml_start);
            lstrcatA(xml, exe);
            lstrcatA(xml, xml_end);
            if (!MultiByteToWideChar(CP_ACP, 0, xml, -1, wide, sizeof xml))
                hr = HRESULT_FROM_WIN32(GetLastError());
            else {
                data = alloc(wide);
                hr = data ? ITaskFolder_RegisterTask(folder, name, data, TASK_CREATE_OR_UPDATE,
                                empty, empty, TASK_LOGON_GROUP, empty, &task) : E_OUTOFMEMORY;
                release(data);
            }
        }
    }
    if (task) IRegisteredTask_Release(task);
    if (folder) ITaskFolder_Release(folder);
    if (service) ITaskService_Release(service);
    release(name);
    release(root);
    uninit();
done:
    if (automation) FreeLibrary(automation);
    if (ole) FreeLibrary(ole);
    if (SUCCEEDED(hr)) return 0;
    return HRESULT_FACILITY(hr) == FACILITY_WIN32 ? HRESULT_CODE(hr) : (DWORD)hr;
}
