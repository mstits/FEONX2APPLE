// Synthetic host for the pinned and installed Vulkan capability handlers.
// Every round uses the same output addresses for both calls so comparison
// includes pNext pointers, padding, ignored fields and untouched array tails.
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan_core.h>
#include <vulkan/vulkan_vi.h>
#include <assert.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static struct VkInstance_T { void *loader; } g_inst;
static struct VkPhysicalDevice_T { void *loader; } g_pdev;
static struct VkDevice_T { void *loader; } g_device;
static struct VkQueue_T { void *loader; } g_queue;
struct VkSurfaceKHR_T { void *win; };
enum { MAX_PUSH_DESCRIPTORS = 32, NODES = 12 };
typedef union {
    VkBaseOutStructure header;
    VkPhysicalDevicePushDescriptorPropertiesKHR push;
    VkPhysicalDeviceVulkan13Features v13;
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT dynamic;
    VkPhysicalDevice4444FormatsFeaturesEXT formats;
    VkPhysicalDeviceSynchronization2Features sync;
    VkPhysicalDeviceDynamicRenderingFeatures rendering;
    VkMemoryDedicatedRequirements dedicated;
} Node;
typedef struct {
    unsigned inits, mode_reads, sdk_reads, dock_reads;
    int logging;
    char logs[4][1024];
    uint32_t version;
    VkInstance instance;
    VkDebugReportCallbackEXT callback;
    VkDevice device;
    VkQueue queues[2];
    VkPhysicalDevice devices[2];
    VkExtensionProperties instance_ext[6], device_ext[12];
    VkLayerProperties instance_layer[2], device_layer[2];
    VkQueueFamilyProperties families[2];
    VkPhysicalDeviceProperties props;
    VkPhysicalDeviceFeatures features;
    VkPhysicalDeviceMemoryProperties memory;
    VkPhysicalDeviceProperties2 props2;
    VkPhysicalDeviceFeatures2 features2;
    VkPhysicalDeviceMemoryProperties2 memory2;
    Node chains[4][NODES];
    void *window;
    VkBool32 supported;
    VkSurfaceCapabilitiesKHR caps;
    VkSurfaceCapabilities2KHR caps2;
    VkSurfaceFormatKHR formats[6];
    VkSurfaceFormat2KHR formats2[6];
    VkPresentModeKHR modes[4];
    VkResult results[24];
    uint32_t counts[9];
} Snapshot;
static Snapshot s;
static unsigned round_id, log_count;
static int g_log, g_ts_ok;
static uint32_t umin(uint32_t a, uint32_t b) { return a < b ? a : b; }
static uint32_t umax(uint32_t a, uint32_t b) { return a > b ? a : b; }
static void *zalloc(size_t n) { void *p = calloc(1, n); assert(p); return p; }
static void dev_init(void) { s.inits++; }
static uint32_t max_viewports(void) {
    static const uint32_t values[] = {1, 16, 0, 2, 8, 1, 16, UINT32_MAX};
    dev_init();
    return values[(round_id >> 3) & 7];
}
int dm_opmode(void) { s.mode_reads++; return !!(round_id & 1); }
int dm_sdk_ounce(void) { s.sdk_reads++; return !!(round_id & 2); }
int dm_vi_docked_res(int *w, int *h) {
    s.dock_reads++;
    *w = (int)(round_id * 83 % 4097);
    *h = (int)(round_id * 19 % 2161);
    return !!(round_id & 4);
}
void dm_log(const char *fmt, ...) {
    assert(log_count < 4);
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(s.logs[log_count++], sizeof s.logs[0], fmt, ap);
    va_end(ap);
}

#define VLOG(...) dm_log("[dm] [vk] " __VA_ARGS__)
#define VK(name, ret, ...) static ret ref_##name(__VA_ARGS__)
#define VKB VK
#define dedicated_req ref_dedicated_req
#define h_vkGetPhysicalDeviceSurfaceCapabilitiesKHR ref_vkGetPhysicalDeviceSurfaceCapabilitiesKHR
#define h_vkGetPhysicalDeviceSurfaceFormatsKHR ref_vkGetPhysicalDeviceSurfaceFormatsKHR
#define h_vkGetDeviceQueue ref_vkGetDeviceQueue
#include "reference.inc"
#undef h_vkGetDeviceQueue
#undef h_vkGetPhysicalDeviceSurfaceFormatsKHR
#undef h_vkGetPhysicalDeviceSurfaceCapabilitiesKHR
#undef dedicated_req
#undef VKB
#undef VK

// Exercise the adapter's declarations, Vulkan PFN checks and big-stack body.
#define DM_REGISTER(...)
void dm_bigstack_enter(void) { abort(); } // Invoke the registered handler directly below.
#include "installed.inc"

static void *chain(Node nodes[NODES], unsigned seed) {
    static const VkStructureType types[] = {
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PUSH_DESCRIPTOR_PROPERTIES_KHR,
        VK_STRUCTURE_TYPE_MEMORY_DEDICATED_REQUIREMENTS,
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT,
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_4444_FORMATS_FEATURES_EXT,
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES,
        VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES,
        VK_STRUCTURE_TYPE_MAX_ENUM,
    };
    VkBaseOutStructure *head = NULL;
    for (unsigned i = 0; i < seed % (NODES + 1); i++) {
        nodes[i].header.sType = types[(seed + i * 5) % 8];
        nodes[i].header.pNext = head;
        head = &nodes[i].header;
    }
    return head;
}

#define CALL(name, ...) (reference ? ref_##name : h_##name)(__VA_ARGS__)
#define SAVE(name, ...) s.results[result++] = CALL(name, __VA_ARGS__)
#define LIST(k, field) &s.counts[k], ((round_id + (k) * 7) % 5 ? s.field : NULL)
static void exercise(int reference) {
    unsigned result = 0;
    memset(&s, 1 + round_id % 255, sizeof s);
    s.inits = s.mode_reads = s.sdk_reads = s.dock_reads = 0;
    log_count = 0;
    g_ts_ok = (round_id >> 6) & 1;
    g_log = -1;
    for (unsigned i = 0; i < 9; i++) {
        unsigned cap = (round_id + 3 * i) % 14;
        s.counts[i] = cap == 13 ? UINT32_MAX : cap;
    }
    const char *layers[] = {NULL, NULL, "VK_LAYER_NN_vi_swapchain", "", "vk_layer_NN_vi_swapchain", "bad", NULL};
    const char *layer = layers[(round_id / 14) % 7];
    SAVE(vkEnumerateInstanceVersion, &s.version);
    SAVE(vkEnumerateInstanceLayerProperties, LIST(0, instance_layer));
    SAVE(vkEnumerateInstanceExtensionProperties, layer, LIST(1, instance_ext));
    static char long_name[640];
    size_t len = (round_id * 31) % sizeof long_name;
    memset(long_name, 'A' + round_id % 26, len);
    long_name[len] = 0;
    const char *names[] = {"VK_KHR_surface", long_name, "extra", "", "VK_KHR_swapchain"};
    VkApplicationInfo app = {
        .pApplicationName = round_id & 2 ? "app" : NULL,
        .pEngineName = round_id & 4 ? "engine" : NULL,
        .apiVersion = round_id * 2654435761u,
    };
    VkInstanceCreateInfo instance = {
        .pApplicationInfo = round_id & 1 ? &app : NULL,
        .enabledLayerCount = round_id,
        .enabledExtensionCount = round_id % 6,
        .ppEnabledExtensionNames = names,
    };
    SAVE(vkCreateInstance, &instance, NULL, &s.instance);
    s.logging = g_log;
    SAVE(vkCreateDebugReportCallbackEXT, s.instance, NULL, NULL, &s.callback);
    CALL(vkDebugReportMessageEXT, s.instance, 0, VK_DEBUG_REPORT_OBJECT_TYPE_UNKNOWN_EXT, 0, 0, -42,
         layer, round_id & 1 ? "diagnostic" : NULL);
    SAVE(vkEnumeratePhysicalDevices, s.instance, LIST(2, devices));
    VkPhysicalDevice pd = &g_pdev;
    SAVE(vkEnumerateDeviceLayerProperties, pd, LIST(3, device_layer));
    SAVE(vkEnumerateDeviceExtensionProperties, pd, layer, LIST(4, device_ext));
    CALL(vkGetPhysicalDeviceQueueFamilyProperties, pd, LIST(5, families));
    CALL(vkGetPhysicalDeviceProperties, pd, &s.props);
    CALL(vkGetPhysicalDeviceFeatures, pd, &s.features);
    CALL(vkGetPhysicalDeviceMemoryProperties, pd, &s.memory);
    s.props2.pNext = chain(s.chains[0], round_id);
    s.features2.pNext = chain(s.chains[1], round_id + 1);
    s.memory2.pNext = chain(s.chains[2], round_id + 2);
    CALL(vkGetPhysicalDeviceProperties2, pd, &s.props2);
    CALL(vkGetPhysicalDeviceFeatures2, pd, &s.features2);
    CALL(vkGetPhysicalDeviceMemoryProperties2, pd, &s.memory2);
    (reference ? ref_dedicated_req : dedicated_req)(chain(s.chains[3], round_id + 3));

    VkDeviceQueueCreateInfo queues[] = {{.queueCount = round_id}, {.queueCount = UINT32_MAX}, {.queueCount = 7}};
    VkDeviceCreateInfo device = {
        .queueCreateInfoCount = round_id % 4,
        .pQueueCreateInfos = queues,
        .enabledExtensionCount = (round_id + 3) % 6,
        .ppEnabledExtensionNames = names,
    };
    SAVE(vkCreateDevice, pd, &device, NULL, &s.device);
    VkDeviceQueueInfo2 info = {.flags = round_id % 3, .queueFamilyIndex = round_id, .queueIndex = 17};
    CALL(vkGetDeviceQueue, s.device, round_id, 0, &s.queues[0]);
    CALL(vkGetDeviceQueue2, s.device, &info, &s.queues[1]);
    VkViSurfaceCreateInfoNN ci = {.window = round_id & 1 ? (void *)&s.queues : NULL};
    VkSurfaceKHR surface;
    SAVE(vkCreateViSurfaceNN, s.instance, &ci, NULL, &surface);
    s.window = surface->win;
    VkPhysicalDeviceSurfaceInfo2KHR surface_info = {.surface = surface};
    SAVE(vkGetPhysicalDeviceSurfaceSupportKHR, pd, round_id % 4, surface, &s.supported);
    SAVE(vkGetPhysicalDeviceSurfaceCapabilitiesKHR, pd, surface, &s.caps);
    SAVE(vkGetPhysicalDeviceSurfaceCapabilities2KHR, pd, &surface_info, &s.caps2);
    SAVE(vkGetPhysicalDeviceSurfaceFormatsKHR, pd, surface, LIST(6, formats));
    SAVE(vkGetPhysicalDeviceSurfaceFormats2KHR, pd, &surface_info, LIST(7, formats2));
    SAVE(vkGetPhysicalDeviceSurfacePresentModesKHR, pd, surface, LIST(8, modes));
    CALL(vkDestroySurfaceKHR, s.instance, surface, NULL);
    CALL(vkDestroySurfaceKHR, s.instance, NULL, NULL);
    CALL(vkDestroyDevice, s.device, NULL);
    CALL(vkDestroyDebugReportCallbackEXT, s.instance, s.callback, NULL);
    CALL(vkDestroyInstance, s.instance, NULL);
    assert(log_count == 4);
}

int main(void) {
    Snapshot expected;
    for (round_id = 0; round_id < 512; round_id++) {
        if (round_id & 8) setenv("DM_VK_LOG", "", 1);
        else unsetenv("DM_VK_LOG");
        exercise(1);
        memcpy(&expected, &s, sizeof s);
        exercise(0);
        const unsigned char *a = (void *)&expected, *b = (void *)&s;
        for (size_t i = 0; i < sizeof s; i++) {
            if (a[i] != b[i]) {
                fprintf(stderr, "Vulkan capabilities round %u byte %zu expected %02x got %02x\n",
                        round_id, i, a[i], b[i]);
                return 1;
            }
        }
    }
    puts("Vulkan capabilities: 512 synthetic rounds passed across 30 entry points");
}
