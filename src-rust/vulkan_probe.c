/* 此助手以另一种 ABI 独立运行；驱动退出、崩溃或卡住均不影响宿主。 */
#include <dlfcn.h>
#include <stddef.h>
#include <stdio.h>
#include <vulkan/vulkan_core.h>

/* 记录只在实例和 Loader 都销毁之后才输出，避免驱动提前退出被判为成功。 */
typedef enum { UNKNOWN, UNAVAILABLE, AVAILABLE } ProbeResult;

/* 这两个返回值证明当前配置无法初始化，并不意味着系统中完全没有安装驱动。 */
static ProbeResult probe_error(VkResult result) {
    return result == VK_ERROR_INCOMPATIBLE_DRIVER || result == VK_ERROR_INITIALIZATION_FAILED
        ? UNAVAILABLE : UNKNOWN;
}

static ProbeResult probe_devices(VkInstance instance, PFN_vkEnumeratePhysicalDevices enumerate) {
    VkPhysicalDevice device = VK_NULL_HANDLE;
    uint32_t count = 1;
    /* 只请求一个设备；若系统还有更多设备，VK_INCOMPLETE 也会交回一个有效句柄。 */
    VkResult result = enumerate(instance, &count, &device);
    if (result == VK_SUCCESS && count == 0) return UNAVAILABLE;
    if (result != VK_SUCCESS && result != VK_INCOMPLETE) return probe_error(result);
    return count == 1 && device != VK_NULL_HANDLE ? AVAILABLE : UNKNOWN;
}

static ProbeResult probe_loader(void *loader) {
    PFN_vkCreateInstance create = (PFN_vkCreateInstance)dlsym(loader, "vkCreateInstance");
    PFN_vkDestroyInstance destroy = (PFN_vkDestroyInstance)dlsym(loader, "vkDestroyInstance");
    PFN_vkEnumeratePhysicalDevices enumerate =
        (PFN_vkEnumeratePhysicalDevices)dlsym(loader, "vkEnumeratePhysicalDevices");
    if (!create || !destroy || !enumerate) return UNKNOWN;
    /* 不请求扩展、验证层或窗口，空应用信息即请求 Vulkan 1.0 实例。 */
    VkInstanceCreateInfo info = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO };
    VkInstance instance = VK_NULL_HANDLE;
    VkResult created = create(&info, NULL, &instance);
    if (created != VK_SUCCESS) return probe_error(created);
    ProbeResult result = probe_devices(instance, enumerate);
    destroy(instance, NULL);
    return result;
}

int main(void) {
    void *loader = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!loader) return 1;
    ProbeResult result = probe_loader(loader);
    if (dlclose(loader) != 0 || result == UNKNOWN) return 1;
    return puts(result == AVAILABLE ? "ssmt4:vulkan:device" : "ssmt4:vulkan:unavailable") == EOF;
}
