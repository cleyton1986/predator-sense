// SPDX-License-Identifier: GPL-2.0-or-later
/*
 *  Acer WMI Laptop Extras
 *
 *  Copyright (C) 2007-2009	Carlos Corbacho <carlos@strangeworlds.co.uk>
 *
 *  Based on acer_acpi:
 *    Copyright (C) 2005-2007	E.M. Smith
 *    Copyright (C) 2007-2008	Carlos Corbacho <cathectic@gmail.com>
 *
 *  Added support for Acer Predator hotkeys:
 *    Copyright (C) 2021        Bernhard Rosenkraenzer <bero@lindev.ch>
 */

/*
 * RTLNX_VER_MIN
 * Evaluates to true if the linux kernel version is equal or higher to the
 * one specfied.
 */
 #define RTLNX_VER_MIN(a_Major, a_Minor, a_Patch) \
 (LINUX_VERSION_CODE >= KERNEL_VERSION(a_Major, a_Minor, a_Patch))

/*
* RTLNX_VER_MAX
* Evaluates to true if the linux kernel version is less to the one specfied
* (exclusive). */
#define RTLNX_VER_MAX(a_Major, a_Minor, a_Patch) \
 (LINUX_VERSION_CODE < KERNEL_VERSION(a_Major, a_Minor, a_Patch))

#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/kernel.h>
#include <linux/module.h>
#include <linux/init.h>
#include <linux/types.h>
#include <linux/dmi.h>
#include <linux/fb.h>
#include <linux/backlight.h>
#include <linux/leds.h>
#include <linux/platform_device.h>
#include <linux/platform_profile.h>
#include <linux/acpi.h>
#include <linux/i8042.h>
#include <linux/rfkill.h>
#include <linux/workqueue.h>
#include <linux/debugfs.h>
#include <linux/seq_file.h>
#include <linux/slab.h>
#include <linux/input.h>
#include <linux/cdev.h>
#include <linux/input/sparse-keymap.h>
#include <acpi/video.h>
#include <linux/hwmon.h>
#include <linux/bitfield.h>
#include <linux/version.h>
#include <linux/delay.h>

/*
 * get_unaligned_le64() used to be reachable only from code this file compiled
 * on 6.14+, which is why this include was version-guarded at all. It is now
 * called unconditionally (see WMI_gaming_execute_u32_u64), so every supported
 * kernel needs it - and older ones spell it <asm/unaligned.h>, before the
 * header moved in v6.12.
 *
 * Probed rather than version-gated on purpose: distributions backport, and
 * getting the cutoff off by one release here is a build failure on every
 * kernel in between rather than something that degrades gracefully.
 */
#if defined(__has_include)
#  if __has_include(<linux/unaligned.h>)
#    include <linux/unaligned.h>
#  else
#    include <asm/unaligned.h>
#  endif
#else
#  include <asm/unaligned.h>
#endif

MODULE_AUTHOR("Carlos Corbacho");
MODULE_DESCRIPTION("Acer Laptop WMI Extras Driver");
MODULE_LICENSE("GPL");

/*
 * Magic Number
 * Meaning is unknown - this number is required for writing to ACPI for AMW0
 * (it's also used in acerhk when directly accessing the BIOS)
 */
#define ACER_AMW0_WRITE	0x9610

/*
 * Bit masks for the AMW0 interface
 */
#define ACER_AMW0_WIRELESS_MASK  0x35
#define ACER_AMW0_BLUETOOTH_MASK 0x34
#define ACER_AMW0_MAILLED_MASK   0x31

/*
 * Method IDs for WMID interface
 */
#define ACER_WMID_GET_WIRELESS_METHODID		1
#define ACER_WMID_GET_BLUETOOTH_METHODID	2
#define ACER_WMID_GET_BRIGHTNESS_METHODID	3
#define ACER_WMID_SET_WIRELESS_METHODID		4
#define ACER_WMID_SET_BLUETOOTH_METHODID	5
#define ACER_WMID_SET_BRIGHTNESS_METHODID	6
#define ACER_WMID_GET_THREEG_METHODID		10
#define ACER_WMID_SET_THREEG_METHODID		11
#define ACER_WMID_SET_GAMINGKBBL_METHODID		20
#define ACER_WMID_GET_GAMINGKBBL_METHODID		21


#define ACER_WMID_SET_GAMING_LED_METHODID 2
#define ACER_WMID_GET_GAMING_LED_METHODID 4
#define ACER_WMID_GET_GAMING_SYS_INFO_METHODID 5
#define ACER_WMID_SET_GAMING_STATIC_LED_METHODID 6
#define ACER_WMID_GET_GAMING_RGB_KB_METHODID 7
#define ACER_WMID_SET_COVER_LOGO_METHODID 12
#define ACER_WMID_GET_COVER_LOGO_METHODID 13
#define ACER_WMID_SET_GAMING_FAN_BEHAVIOR 14
/* PWM fan control method ids (ported from mainline acer-wmi) */
#define ACER_WMID_SET_GAMING_FAN_BEHAVIOR_METHODID 14
#define ACER_WMID_GET_GAMING_FAN_BEHAVIOR_METHODID 15
#define ACER_WMID_SET_GAMING_FAN_SPEED_METHODID 16
#define ACER_WMID_GET_GAMING_FAN_SPEED_METHODID 17
#define ACER_WMID_SET_GAMING_MISC_SETTING_METHODID 22
#define ACER_WMID_GET_GAMING_MISC_SETTING_METHODID 23

/* PWM fan control bitfields (ported from mainline acer-wmi) */
#define ACER_GAMING_FAN_BEHAVIOR_CPU BIT(0)
#define ACER_GAMING_FAN_BEHAVIOR_GPU BIT(3)
#define ACER_GAMING_FAN_BEHAVIOR_STATUS_MASK GENMASK_ULL(7, 0)
#define ACER_GAMING_FAN_BEHAVIOR_ID_MASK GENMASK_ULL(15, 0)
#define ACER_GAMING_FAN_BEHAVIOR_SET_CPU_MODE_MASK GENMASK(17, 16)
#define ACER_GAMING_FAN_BEHAVIOR_SET_GPU_MODE_MASK GENMASK(23, 22)
#define ACER_GAMING_FAN_BEHAVIOR_GET_CPU_MODE_MASK GENMASK(9, 8)
#define ACER_GAMING_FAN_BEHAVIOR_GET_GPU_MODE_MASK GENMASK(15, 14)

#define ACER_GAMING_FAN_SPEED_STATUS_MASK GENMASK_ULL(7, 0)
#define ACER_GAMING_FAN_SPEED_ID_MASK GENMASK_ULL(7, 0)
#define ACER_GAMING_FAN_SPEED_VALUE_MASK GENMASK_ULL(15, 8)

#define ACER_GAMING_MISC_SETTING_STATUS_MASK GENMASK_ULL(7, 0)
#define ACER_GAMING_MISC_SETTING_INDEX_MASK GENMASK_ULL(7, 0)
#define ACER_GAMING_MISC_SETTING_VALUE_MASK GENMASK_ULL(15, 8)

#define ACER_PREDATOR_V4_RETURN_STATUS_BIT_MASK GENMASK_ULL(7, 0)
#define ACER_PREDATOR_V4_SENSOR_INDEX_BIT_MASK GENMASK_ULL(15, 8)
#define ACER_PREDATOR_V4_SENSOR_READING_BIT_MASK GENMASK_ULL(23, 8)
#define ACER_PREDATOR_V4_SUPPORTED_SENSORS_BIT_MASK GENMASK_ULL(39, 24)

#define ACER_PREDATOR_V4_THERMAL_PROFILE_EC_OFFSET 0x54

#define ACER_PREDATOR_V4_FAN_SPEED_READ_BIT_MASK GENMASK(20, 8)

/*
 * Acer ACPI method GUIDs
 */
#define AMW0_GUID1		"67C3371D-95A3-4C37-BB61-DD47B491DAAB"
#define AMW0_GUID2		"431F16ED-0C2B-444C-B267-27DEB140CF9C"
#define WMID_GUID1		"6AF4F258-B401-42FD-BE91-3D4AC2D7C0D3"
#define WMID_GUID2		"95764E09-FB56-4E83-B31A-37761F60994A"
#define WMID_GUID3		"61EF69EA-865C-4BC3-A502-A0DEBA0CB531"
#define WMID_GUID4		"7A4DDFE7-5B5D-40B4-8595-4408E0CC7F56"

/*
 * Acer ACPI event GUIDs
 */
#define ACERWMID_EVENT_GUID "676AA15E-6A47-4D9F-A2CC-1E6D18D14026"

MODULE_ALIAS("wmi:67C3371D-95A3-4C37-BB61-DD47B491DAAB");
MODULE_ALIAS("wmi:6AF4F258-B401-42FD-BE91-3D4AC2D7C0D3");
MODULE_ALIAS("wmi:676AA15E-6A47-4D9F-A2CC-1E6D18D14026");

enum acer_wmi_event_ids {
	WMID_HOTKEY_EVENT = 0x1,
	WMID_ACCEL_OR_KBD_DOCK_EVENT = 0x5,
	WMID_GAMING_TURBO_KEY_EVENT = 0x7,
};

enum acer_wmi_predator_v4_sys_info_command {
	ACER_WMID_CMD_GET_PREDATOR_V4_BAT_STATUS = 0x02,
	ACER_WMID_CMD_GET_PREDATOR_V4_CPU_FAN_SPEED = 0x0201,
	ACER_WMID_CMD_GET_PREDATOR_V4_GPU_FAN_SPEED = 0x0601,
};

enum acer_wmi_predator_v4_sensor_id {
	ACER_WMID_SENSOR_CPU_TEMPERATURE	= 0x01,
	ACER_WMID_SENSOR_CPU_FAN_SPEED		= 0x02,
	ACER_WMID_SENSOR_EXTERNAL_TEMPERATURE_2 = 0x03,
	ACER_WMID_SENSOR_GPU_FAN_SPEED		= 0x06,
	ACER_WMID_SENSOR_GPU_TEMPERATURE	= 0x0A,
};

enum acer_wmi_predator_v4_oc {
	ACER_WMID_OC_NORMAL			= 0x0000,
	ACER_WMID_OC_TURBO			= 0x0002,
};

/* PWM fan control enums (ported from mainline acer-wmi) */
enum acer_wmi_gaming_fan_id {
	ACER_WMID_CPU_FAN	= 0x01,
	ACER_WMID_GPU_FAN	= 0x04,
};

enum acer_wmi_gaming_fan_mode {
	ACER_WMID_FAN_MODE_AUTO		= 0x01,
	ACER_WMID_FAN_MODE_TURBO	= 0x02,
	ACER_WMID_FAN_MODE_CUSTOM	= 0x03,
};

enum acer_wmi_gaming_misc_setting {
	ACER_WMID_MISC_SETTING_GPU_MODE			= 0x0002,
	ACER_WMID_MISC_SETTING_OC_1			= 0x0005,
	ACER_WMID_MISC_SETTING_OC_2			= 0x0007,
	ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES	= 0x000A,
	ACER_WMID_MISC_SETTING_PLATFORM_PROFILE		= 0x000B,
};

static const struct key_entry acer_wmi_keymap[] __initconst = {
	{KE_KEY, 0x01, {KEY_WLAN} },     /* WiFi */
	{KE_KEY, 0x03, {KEY_WLAN} },     /* WiFi */
	{KE_KEY, 0x04, {KEY_WLAN} },     /* WiFi */
	{KE_KEY, 0x12, {KEY_BLUETOOTH} },	/* BT */
	{KE_KEY, 0x21, {KEY_PROG1} },    /* Backup */
	{KE_KEY, 0x22, {KEY_PROG2} },    /* Arcade */
	{KE_KEY, 0x23, {KEY_PROG3} },    /* P_Key */
	{KE_KEY, 0x24, {KEY_PROG4} },    /* Social networking_Key */
	{KE_KEY, 0x27, {KEY_HELP} },
	{KE_KEY, 0x29, {KEY_PROG3} },    /* P_Key for TM8372 */
	{KE_IGNORE, 0x41, {KEY_MUTE} },
	{KE_IGNORE, 0x42, {KEY_PREVIOUSSONG} },
	{KE_IGNORE, 0x4d, {KEY_PREVIOUSSONG} },
	{KE_IGNORE, 0x43, {KEY_NEXTSONG} },
	{KE_IGNORE, 0x4e, {KEY_NEXTSONG} },
	{KE_IGNORE, 0x44, {KEY_PLAYPAUSE} },
	{KE_IGNORE, 0x4f, {KEY_PLAYPAUSE} },
	{KE_IGNORE, 0x45, {KEY_STOP} },
	{KE_IGNORE, 0x50, {KEY_STOP} },
	{KE_IGNORE, 0x48, {KEY_VOLUMEUP} },
	{KE_IGNORE, 0x49, {KEY_VOLUMEDOWN} },
	{KE_IGNORE, 0x4a, {KEY_VOLUMEDOWN} },
	/*
	 * 0x61 is KEY_SWITCHVIDEOMODE. Usually this is a duplicate input event
	 * with the "Video Bus" input device events. But sometimes it is not
	 * a dup. Map it to KEY_UNKNOWN instead of using KE_IGNORE so that
	 * udev/hwdb can override it on systems where it is not a dup.
	 */
	{KE_KEY, 0x61, {KEY_UNKNOWN} },
	{KE_IGNORE, 0x62, {KEY_BRIGHTNESSUP} },
	{KE_IGNORE, 0x63, {KEY_BRIGHTNESSDOWN} },
	{KE_KEY, 0x64, {KEY_SWITCHVIDEOMODE} },	/* Display Switch */
	{KE_IGNORE, 0x81, {KEY_SLEEP} },
	{KE_KEY, 0x82, {KEY_TOUCHPAD_TOGGLE} },	/* Touch Pad Toggle */
	{KE_IGNORE, 0x84, {KEY_KBDILLUMTOGGLE} }, /* Automatic Keyboard background light toggle */
	{KE_KEY, KEY_TOUCHPAD_ON, {KEY_TOUCHPAD_ON} },
	{KE_KEY, KEY_TOUCHPAD_OFF, {KEY_TOUCHPAD_OFF} },
	{KE_IGNORE, 0x83, {KEY_TOUCHPAD_TOGGLE} },
	{KE_KEY, 0x85, {KEY_TOUCHPAD_TOGGLE} },
	{KE_KEY, 0x86, {KEY_WLAN} },
	{KE_KEY, 0x87, {KEY_POWER} },
	/* Acer Predator macro keys:
		* 0xdaXY:
		*   da   - magic value (preDAtor)
		*     X  - macro key selector state (0: red, 1: blue, 2: green)
		*      Y - key pressed (0: 1, 1: 2, ...) */
	{KE_KEY, 0xda00, {KEY_PROG1} },
	{KE_KEY, 0xda01, {KEY_PROG2} },
	{KE_KEY, 0xda02, {KEY_PROG3} },
	{KE_KEY, 0xda03, {KEY_PROG4} },
	{KE_KEY, 0xda04, {KEY_F13} },
	{KE_KEY, 0xda10, {KEY_F14} },
	{KE_KEY, 0xda11, {KEY_F15} },
	{KE_KEY, 0xda12, {KEY_F16} },
	{KE_KEY, 0xda13, {KEY_F17} },
	{KE_KEY, 0xda14, {KEY_F18} },
	{KE_KEY, 0xda20, {KEY_F19} },
	{KE_KEY, 0xda21, {KEY_F20} },
	{KE_KEY, 0xda22, {KEY_F21} },
	{KE_KEY, 0xda23, {KEY_F22} },
	{KE_KEY, 0xda24, {KEY_F23} },
	{KE_END, 0}
};

static struct input_dev *acer_wmi_input_dev;
static struct input_dev *acer_wmi_accel_dev;

struct event_return_value {
	u8 function;
	u8 key_num;
	u16 device_state;
	u16 reserved1;
	u8 kbd_dock_state;
	u8 reserved2;
} __packed;

/*
 * GUID3 Get Device Status device flags
 */
#define ACER_WMID3_GDS_WIRELESS		(1<<0)	/* WiFi */
#define ACER_WMID3_GDS_THREEG		(1<<6)	/* 3G */
#define ACER_WMID3_GDS_WIMAX		(1<<7)	/* WiMAX */
#define ACER_WMID3_GDS_BLUETOOTH	(1<<11)	/* BT */
#define ACER_WMID3_GDS_RFBTN		(1<<14)	/* RF Button */

#define ACER_WMID3_GDS_TOUCHPAD		(1<<1)	/* Touchpad */

/*
 * Gaming functions user-space communication
 * A character drive will be exposed in /dev/acer-gkbbl as char block for keyboard dynamic backlight config
 * Config length is 16 bytes
 */

#define GAMING_KBBL_CHR "acer-gkbbl"
#define GAMING_KBBL_CONFIG_LEN 16


/*
 * Gaming functions user-space communication
 * A character drive will be exposed in /dev/acer-gkbbl-static as char block for keyboard static backlight config
 * Config length is 16 bytes
 */

#define GAMING_KBBL_STATIC_CHR "acer-gkbbl-static"
#define GAMING_KBBL_STATIC_CONFIG_LEN 4

/* Hotkey Customized Setting and Acer Application Status.
 * Set Device Default Value and Report Acer Application Status.
 * When Acer Application starts, it will run this method to inform
 * BIOS/EC that Acer Application is on.
 * App Status
 *	Bit[0]: Launch Manager Status
 *	Bit[1]: ePM Status
 *	Bit[2]: Device Control Status
 *	Bit[3]: Acer Power Button Utility Status
 *	Bit[4]: RF Button Status
 *	Bit[5]: ODD PM Status
 *	Bit[6]: Device Default Value Control
 *	Bit[7]: Hall Sensor Application Status
 */
struct func_input_params {
	u8 function_num;        /* Function Number */
	u16 commun_devices;     /* Communication type devices default status */
	u16 devices;            /* Other type devices default status */
	u8 app_status;          /* Acer Device Status. LM, ePM, RF Button... */
	u8 app_mask;		/* Bit mask to app_status */
	u8 reserved;
} __packed;

struct func_return_value {
	u8 error_code;          /* Error Code */
	u8 ec_return_value;     /* EC Return Value */
	u16 reserved;
} __packed;

struct wmid3_gds_set_input_param {     /* Set Device Status input parameter */
	u8 function_num;        /* Function Number */
	u8 hotkey_number;       /* Hotkey Number */
	u16 devices;            /* Set Device */
	u8 volume_value;        /* Volume Value */
} __packed;

struct wmid3_gds_get_input_param {     /* Get Device Status input parameter */
	u8 function_num;	/* Function Number */
	u8 hotkey_number;	/* Hotkey Number */
	u16 devices;		/* Get Device */
} __packed;

struct wmid3_gds_return_value {	/* Get Device Status return value*/
	u8 error_code;		/* Error Code */
	u8 ec_return_value;	/* EC Return Value */
	u16 devices;		/* Current Device Status */
	u32 reserved;
} __packed;

struct hotkey_function_type_aa {
	u8 type;
	u8 length;
	u16 handle;
	u16 commun_func_bitmap;
	u16 application_func_bitmap;
	u16 media_func_bitmap;
	u16 display_func_bitmap;
	u16 others_func_bitmap;
	u8 commun_fn_key_number;
} __packed;

/*
 * Interface capability flags
 */
#define ACER_CAP_MAILLED		BIT(0)
#define ACER_CAP_WIRELESS		BIT(1)
#define ACER_CAP_BLUETOOTH		BIT(2)
#define ACER_CAP_BRIGHTNESS		BIT(3)
#define ACER_CAP_THREEG			BIT(4)
#define ACER_CAP_SET_FUNCTION_MODE	BIT(5)
#define ACER_CAP_KBD_DOCK		BIT(6)
#define ACER_CAP_TURBO_OC		BIT(7)
#define ACER_CAP_TURBO_LED		BIT(8)
#define ACER_CAP_TURBO_FAN		BIT(9)
#define ACER_CAP_PLATFORM_PROFILE	BIT(10)
#define ACER_CAP_FAN_SPEED_READ		BIT(11)
#define ACER_CAP_GAMINGKB		BIT(12)
#define ACER_CAP_GAMINGKB_STATIC	BIT(13)
#define ACER_CAP_PWM			BIT(14)

/*
 * Interface type flags
 */
enum interface_flags {
	ACER_AMW0,
	ACER_AMW0_V2,
	ACER_WMID,
	ACER_WMID_v2,
	ACER_WMID_GAMING,
};

#define ACER_DEFAULT_WIRELESS  0
#define ACER_DEFAULT_BLUETOOTH 0
#define ACER_DEFAULT_MAILLED   0
#define ACER_DEFAULT_THREEG    0

static int max_brightness = 0xF;

static int mailled = -1;
static int brightness = -1;
static int threeg = -1;
static int force_series;
static int force_caps = -1;
static bool ec_raw_mode;
static bool has_type_aa;
static int turbo_state = 0;
/*
 * Serialises turbo_state and the LED/fan/overclock writes that go with it
 * between the key (WMI notify), the sysfs attribute and the seed at
 * probe/resume, so a key press and a write from Predator Sense cannot
 * interleave and leave the flag disagreeing with the LED. All callers run
 * in process context.
 */
static DEFINE_MUTEX(turbo_lock);
static u16 commun_func_bitmap;
static u8 commun_fn_key_number;
static u8 macro_key_state = 0;
static bool cycle_gaming_thermal_profile = true;
static bool predator_v4;
static bool enable_all;

module_param(mailled, int, 0444);
module_param(brightness, int, 0444);
module_param(threeg, int, 0444);
module_param(force_series, int, 0444);
module_param(force_caps, int, 0444);
module_param(ec_raw_mode, bool, 0444);
module_param(cycle_gaming_thermal_profile, bool, 0644);
module_param(predator_v4, bool, 0444);
module_param(enable_all, bool, 0444);
MODULE_PARM_DESC(mailled, "Set initial state of Mail LED");
MODULE_PARM_DESC(brightness, "Set initial LCD backlight brightness");
MODULE_PARM_DESC(threeg, "Set initial state of 3G hardware");
MODULE_PARM_DESC(force_series, "Force a different laptop series");
MODULE_PARM_DESC(force_caps, "Force the capability bitmask to this value");
MODULE_PARM_DESC(ec_raw_mode, "Enable EC raw mode");
MODULE_PARM_DESC(cycle_gaming_thermal_profile,
	"Set thermal mode key in cycle mode. Disabling it sets the mode key in turbo toggle mode");
MODULE_PARM_DESC(predator_v4,
	"Enable features for predator laptops that use predator sense v4");
MODULE_PARM_DESC(enable_all,
	"EXPERIMENTAL: force all optional predator_v4 features on (turbo, fan read/PWM, gaming keyboard) on hardware with no matching DMI quirk. Try this on unsupported models and report what works.");

#ifdef lts
int platform_profile_remove()
{
	return 0;
}
int platform_profile_register(struct platform_profile_handler* platform_profile_handler)
{
	return 0;
}
void platform_profile_notify()
{
}
#endif

struct acer_data {
	int mailled;
	int threeg;
	int brightness;
};

struct acer_debug {
	struct dentry *root;
	u32 wmid_devices;
};

static struct rfkill *wireless_rfkill;
static struct rfkill *bluetooth_rfkill;
static struct rfkill *threeg_rfkill;
static bool rfkill_inited;

/* Each low-level interface must define at least some of the following */
struct wmi_interface {
	/* The WMI device type */
	u32 type;

	/* The capabilities this interface provides */
	u32 capability;

	/* Private data for the current interface */
	struct acer_data data;

	/* debugfs entries associated with this interface */
	struct acer_debug debug;
};

/* The static interface pointer, points to the currently detected interface */
static struct wmi_interface *interface;

/* The static gaming interface pointer, points to the currently detected gaming interface */
static struct wmi_interface *gaming_interface;

/*
 * Character device registration
 * GAMING_KBBL_MINOR -> used to configure gaming rgb keyboard backlights from user-space
 */

#define GAMING_KBBL_MINOR 0
#define GAMING_KBBL_STATIC_MINOR 0


static dev_t gkbbl_static_dev; // Global variable to store the static kbbl device
static dev_t gkbbl_dynamic_dev; // Global variable to store the dynamic kbbl device


/*
 * Embedded Controller quirks
 * Some laptops require us to directly access the EC to either enable or query
 * features that are not available through WMI.
 */

struct quirk_entry {
	u8 wireless;
	u8 mailled;
	s8 brightness;
	u8 bluetooth;
	u8 turbo;
	u8 cpu_fans;
	u8 gpu_fans;
	u8 predator_v4;
	u8 pwm;
	/*
	 * Read-only fan_behavior attribute (WMI method 15) on any kernel, for
	 * models whose WMI fan path is still being verified on kernels below
	 * 6.14, where the PWM path is not built. Never writes anything.
	 */
	u8 wmi_fan_behavior_read;
	u8 four_zone_kb;
	u8 lightbar_zones;
	/* Physical base of the EC window ERM2, for direct light bar colours. */
	u32 lightbar_erm2;
};

static struct quirk_entry *quirks;

static void __init set_quirks(void)
{
	if (quirks->mailled)
		interface->capability |= ACER_CAP_MAILLED;

	if (quirks->brightness)
		interface->capability |= ACER_CAP_BRIGHTNESS;

	if (quirks->turbo)
		interface->capability |= ACER_CAP_TURBO_OC | ACER_CAP_TURBO_LED
					 | ACER_CAP_TURBO_FAN;

	if (quirks->predator_v4)
		interface->capability |= ACER_CAP_PLATFORM_PROFILE |
					 ACER_CAP_FAN_SPEED_READ;

	/* Enable fan speed reading for models with cpu_fans/gpu_fans even without predator_v4 */
	if (quirks->cpu_fans || quirks->gpu_fans)
		interface->capability |= ACER_CAP_FAN_SPEED_READ;

	if (quirks->pwm)
		interface->capability |= ACER_CAP_PWM;
}

static int __init dmi_matched(const struct dmi_system_id *dmi)
{
	quirks = dmi->driver_data;
	pr_info("matched DMI quirk entry: %s\n", dmi->ident);
	return 1;
}

static int __init set_force_caps(const struct dmi_system_id *dmi)
{
	if (force_caps == -1) {
		force_caps = (uintptr_t)dmi->driver_data;
		pr_info("Found %s, set force_caps to 0x%x\n", dmi->ident, force_caps);
	}
	return 1;
}

static struct quirk_entry quirk_unknown = {
};

static struct quirk_entry quirk_acer_aspire_1520 = {
	.brightness = -1,
};

static struct quirk_entry quirk_acer_travelmate_2490 = {
	.mailled = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_51s = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_52s = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_52 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

/*
 * PH16-71 (Helios 16, 2023): mainline acer-wmi marks it predator_v4. The
 * fan "preset" EC bytes (0x21/0x22, PH315-54 values) are accepted and read
 * back on this EC but change nothing - fan RPM stays put through a Max write
 * - so fan control has to go through the predator_v4 WMI PWM methods (14/16),
 * the same ones the PH16-72/PHN16-72 sibling already uses. Firmware-gated
 * like every other WMI call here: rejected means no-op, not a bad write.
 */
static struct quirk_entry quirk_acer_predator_ph16_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
	.lightbar_zones = 1,
	/* ERM2, the DSDT's SystemMemory OperationRegion (BIOS V1.18). */
	.lightbar_erm2 = 0xFE708F00,
};


/*
 * PHN16-71 (issue #82): mainline acer-wmi marks it predator_v4, and the
 * official Windows app never writes EC fan bytes on this generation, it only
 * calls the WMI fan-behavior/fan-speed methods (same ones the PH16-71 sibling
 * above needed). Without .predator_v4/.pwm the reporter saw fan writes flash
 * the keyboard and move no air, and the mode key do nothing, because
 * ACER_CAP_PWM and ACER_CAP_PLATFORM_PROFILE were never set. Same-family
 * inference, not yet confirmed on a PHN16-71: the calls are firmware-gated,
 * a rejected one is a no-op.
 */
static struct quirk_entry quirk_acer_predator_phn16_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
};

/*
 * PHN16S-71 keeps the EC-preset quirk it always had. The Windows data puts it
 * in a newer generation than PHN16-71, so it must not follow that change.
 */
static struct quirk_entry quirk_acer_predator_phn16s_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_phn16_72 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
};

/*
 * PHN16-73 (Macan_ARX). predator_v4 + pwm enabled based on mainline acer-wmi
 * marking the related PHN16-72/PH16-72 generation with .pwm = 1. PWM fan
 * control is EXPERIMENTAL on this exact model (not verified on real hardware).
 *
 * four_zone_kb = 1: this generation's static RGB WMI method appears to expect
 * the zone/color payload packed as a u64 argument (matching linuwu-sense's
 * approach for the same predator_v4/nitro_v4 family) rather than the raw
 * 4-byte ACPI buffer used by older models. EXPERIMENTAL, not verified.
 */
static struct quirk_entry quirk_acer_predator_phn16_73 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
	.four_zone_kb = 1,
};

/*
 * PH18-73 (Helios 18, board Vantage_ARX): the same 2025 `_ARX` generation as
 * the PHN16-73 (Macan_ARX) entry above. The official app keeps a capability
 * file per model, and its PH18-73 one declares
 * `keyboard_device: Helios_Vantage_ARX` with
 * `Lighting: {keyboard, magkey, infinitering, milkyway, mculogo, interactive,
 * DynamicLighting}`.
 *
 * Measured on a PH18-73 (BIOS V1.54) on 2026-12-04: mainline acer-wmi already
 * binds this board - it exposes the `acer` hwmon with `fan1_input`/`fan2_input`
 * and `/sys/firmware/acpi/platform_profile` with all five profiles - and the
 * WMID_GUID4 get-gaming-kb-backlight method answers with a real payload (a
 * third-party driver on that machine reads `0,0,1,0,0,174,199` and
 * `00aec7,00aec7,00aec7,000000,1` out of it). What this chassis lacks is the
 * `/dev/acer-gkbbl-0` node this quirk creates, and a *writable* `turbo_state`:
 * mainline only offers a read-only `…/acer-wmi/turbo_sense/turbo_state`
 * (mode 0444).
 *
 * Deliberately no `.lightbar_zones` and no `.lightbar_erm2`: the rear light on
 * this chassis is not behind WMI at all, it is the USB strip `0d62:a21a`, which
 * userspace drives through `hardware::light_bar`'s UsbStrip transport.
 *
 * EXPERIMENTAL on this exact model: turbo, PWM fan control and the four-zone
 * payload format are taken from the PHN16-73 sibling plus the live read of the
 * method above. The methods exist here; none of them has been watched working
 * on hardware yet.
 */
static struct quirk_entry quirk_acer_predator_ph18_73 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
	.four_zone_kb = 1,
};

static struct quirk_entry quirk_acer_predator_phn18_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_53 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_54 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph315_55 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_predator_ph317_53 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
/*
 * PH317-54, issue #39: this firmware answers 0x2 for the predator_v4
 * sub-functions, so that path has to stay off, but ACER_CAP_PWM only
 * depends on quirks->pwm (see find_quirks()) - the two are independent.
 * Confirmed on real hardware: fan1/fan2 respond monotonically to pwm1/pwm2
 * from 50% up (with a floor around 3000/3540 RPM below that), and turbo
 * measurably drops package thermal throttling to zero.
 */
static struct quirk_entry quirk_acer_predator_ph317_54 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.pwm = 1,
};
/*
 * PH317-56, issue #104: the EC fan preset bytes differ from the PH315-54's,
 * so the app refuses them here. The official app drives Auto/Max through
 * the WMI fan behavior methods (14/15) instead, and the WMI fan RPM readings
 * already match the EC on this model. Step 1 is read only: fan_behavior
 * reports what method 15 answers, so the owner can check it before any
 * write is enabled.
 */
static struct quirk_entry quirk_acer_predator_ph317_56 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.wmi_fan_behavior_read = 1,
};
static struct quirk_entry quirk_acer_predator_ph517_51 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_ph517_52 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_ph517_61 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_ph717_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_ph717_72 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt314_52s = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt315_51 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt315_52 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt316_51 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt316_51s = {
    .turbo = 1,
    .cpu_fans = 1,
    .gpu_fans = 1,
};
static struct quirk_entry quirk_acer_predator_pt515_51 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 2,
};
static struct quirk_entry quirk_acer_predator_pt515_52 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 2,
};
static struct quirk_entry quirk_acer_predator_pt516_52s = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 2,
};
static struct quirk_entry quirk_acer_predator_pt917_71 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
};

static struct quirk_entry quirk_acer_nitro_an515_58 = {
	.turbo = 1,
	.cpu_fans = 1,
	.gpu_fans = 1,
	.predator_v4 = 1,
	.pwm = 1,
};

static struct quirk_entry quirk_acer_predator_v4 = {
	.predator_v4 = 1,
};

/* This AMW0 laptop has no bluetooth */
static struct quirk_entry quirk_medion_md_98300 = {
	.wireless = 1,
};

static struct quirk_entry quirk_fujitsu_amilo_li_1718 = {
	.wireless = 2,
};

static struct quirk_entry quirk_lenovo_ideapad_s205 = {
	.wireless = 3,
};

/* The Aspire One has a dummy ACPI-WMI interface - disable it */
static const struct dmi_system_id acer_blacklist[] __initconst = {
	{
		.ident = "Acer Aspire One (SSD)",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "AOA110"),
		},
	},
	{
		.ident = "Acer Aspire One (HDD)",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "AOA150"),
		},
	},
	{}
};

static const struct dmi_system_id amw0_whitelist[] __initconst = {
	{
		.ident = "Acer",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
		},
	},
	{
		.ident = "Gateway",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Gateway"),
		},
	},
	{
		.ident = "Packard Bell",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Packard Bell"),
		},
	},
	{}
};

/*
 * This quirk table is only for Acer/Gateway/Packard Bell family
 * that those machines are supported by acer-wmi driver.
 */
static const struct dmi_system_id acer_quirks[] __initconst = {
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 1360",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 1360"),
		},
		.driver_data = &quirk_acer_aspire_1520,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH16-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PH16-71"),
		},
		.driver_data = &quirk_acer_predator_ph16_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PHN16-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PHN16-71"),
		},
		.driver_data = &quirk_acer_predator_phn16_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PHN16S-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PHN16S-71"),
		},
		.driver_data = &quirk_acer_predator_phn16s_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PHN16-72",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PHN16-72"),
		},
		.driver_data = &quirk_acer_predator_phn16_72,
	},
	/*
	 * PH16-72 (no "N"), issue #26: same 14th-gen predator_v4 chassis as
	 * PHN16-72 above (mainline acer-wmi's own comment for this quirk
	 * struct already names both SKUs), just a different DMI product_name
	 * string reported by this board's firmware - same "N"-less/with-"N"
	 * naming split already seen and fixed once for PH16-71/PHN16-71 and
	 * PHN16-71/PHN16S-71. Without this entry dmi_check_system() never
	 * matches, predator_v4 stays unset, and every feature gated on it
	 * (platform_profile, PWM fan control, turbo) silently no-ops even
	 * though the physical hardware button still works - exactly what was
	 * reported. RGB is unaffected by this (issue #26's RGB failure is the
	 * unrelated 2024+ HID chip, see magic_rgb.rs).
	 */
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH16-72",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PH16-72"),
		},
		.driver_data = &quirk_acer_predator_phn16_72,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PHN18-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR,"Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME,"Predator PHN18-71"),
		},
		.driver_data = &quirk_acer_predator_phn18_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 1520",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 1520"),
		},
		.driver_data = &quirk_acer_aspire_1520,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 3100",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 3100"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 3610",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 3610"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 5100",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 5100"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 5610",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 5610"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 5630",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 5630"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 5650",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 5650"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 5680",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 5680"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Aspire 9110",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire 9110"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer TravelMate 2490",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "TravelMate 2490"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer TravelMate 4200",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "TravelMate 4200"),
		},
		.driver_data = &quirk_acer_travelmate_2490,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH314-51s",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH314-51s"),
		},
		.driver_data = &quirk_acer_predator_ph315_51s,
	},
		{
		.callback = dmi_matched,
		.ident = "Acer Predator PH314-52s",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH314-52s"),
		},
		.driver_data = &quirk_acer_predator_ph315_52s,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH315-52",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH315-52"),
		},
		.driver_data = &quirk_acer_predator_ph315_52,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH315-53",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH315-53"),
		},
		.driver_data = &quirk_acer_predator_ph315_53,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH315-54",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH315-54"),
		},
		.driver_data = &quirk_acer_predator_ph315_54,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH315-55",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH315-55"),
		},
		.driver_data = &quirk_acer_predator_ph315_55,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH317-53",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH317-53"),
		},
		.driver_data = &quirk_acer_predator_ph317_53,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH317-54",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH317-54"),
		},
		.driver_data = &quirk_acer_predator_ph317_54,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH317-56",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH317-56"),
		},
		.driver_data = &quirk_acer_predator_ph317_56,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH517-51",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH517-51"),
		},
		.driver_data = &quirk_acer_predator_ph517_51,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH517-52",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH517-52"),
		},
		.driver_data = &quirk_acer_predator_ph517_52,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH517-61",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH517-61"),
		},
		.driver_data = &quirk_acer_predator_ph517_61,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH717-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH717-71"),
		},
		.driver_data = &quirk_acer_predator_ph717_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH717-72",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH717-72"),
		},
		.driver_data = &quirk_acer_predator_ph717_72,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT315-51",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT315-51"),
		},
		.driver_data = &quirk_acer_predator_pt315_51,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT314-52S",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT314-52s"),
		},
		.driver_data = &quirk_acer_predator_pt314_52s,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT315-52",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT315-52"),
		},
		.driver_data = &quirk_acer_predator_pt315_52,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT515-51",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT515-51"),
		},
		.driver_data = &quirk_acer_predator_pt515_51,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT316-51",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT316-51"),
		},
		.driver_data = &quirk_acer_predator_pt316_51,
	},
	{
	    .callback = dmi_matched,
        .ident = "Acer Predator PT316-51s",
        .matches = {
            DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
            DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT316-51s"),
        },
        .driver_data = &quirk_acer_predator_pt316_51s,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT515-52",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT515-52"),
		},
		.driver_data = &quirk_acer_predator_pt515_52,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT516-52s",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT516-52s"),
		},
		.driver_data = &quirk_acer_predator_pt516_52s,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PT917-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PT917-71"),
		},
		.driver_data = &quirk_acer_predator_pt917_71,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Nitro AN515-58",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Nitro AN515-58"),
		},
		.driver_data = &quirk_acer_nitro_an515_58,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PHN16-73",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PHN16-73"),
		},
		.driver_data = &quirk_acer_predator_phn16_73,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH18-73",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH18-73"),
		},
		.driver_data = &quirk_acer_predator_ph18_73,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH16-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH16-71"),
		},
		.driver_data = &quirk_acer_predator_v4,
	},
	{
		.callback = dmi_matched,
		.ident = "Acer Predator PH18-71",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Predator PH18-71"),
		},
		.driver_data = &quirk_acer_predator_v4,
	},
	{
		.callback = set_force_caps,
		.ident = "Acer Aspire Switch 10E SW3-016",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire SW3-016"),
		},
		.driver_data = (void *)ACER_CAP_KBD_DOCK,
	},
	{
		.callback = set_force_caps,
		.ident = "Acer Aspire Switch 10 SW5-012",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Aspire SW5-012"),
		},
		.driver_data = (void *)ACER_CAP_KBD_DOCK,
	},
	{
		.callback = set_force_caps,
		.ident = "Acer Aspire Switch V 10 SW5-017",
		.matches = {
			DMI_EXACT_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_EXACT_MATCH(DMI_PRODUCT_NAME, "SW5-017"),
		},
		.driver_data = (void *)ACER_CAP_KBD_DOCK,
	},
	{
		.callback = set_force_caps,
		.ident = "Acer One 10 (S1003)",
		.matches = {
			DMI_EXACT_MATCH(DMI_SYS_VENDOR, "Acer"),
			DMI_EXACT_MATCH(DMI_PRODUCT_NAME, "One S1003"),
		},
		.driver_data = (void *)ACER_CAP_KBD_DOCK,
	},
	{}
};

/*
 * This quirk list is for those non-acer machines that have AMW0_GUID1
 * but supported by acer-wmi in past days. Keeping this quirk list here
 * is only for backward compatible. Please do not add new machine to
 * here anymore. Those non-acer machines should be supported by
 * appropriate wmi drivers.
 */
static const struct dmi_system_id non_acer_quirks[] __initconst = {
	{
		.callback = dmi_matched,
		.ident = "Fujitsu Siemens Amilo Li 1718",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "FUJITSU SIEMENS"),
			DMI_MATCH(DMI_PRODUCT_NAME, "AMILO Li 1718"),
		},
		.driver_data = &quirk_fujitsu_amilo_li_1718,
	},
	{
		.callback = dmi_matched,
		.ident = "Medion MD 98300",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "MEDION"),
			DMI_MATCH(DMI_PRODUCT_NAME, "WAM2030"),
		},
		.driver_data = &quirk_medion_md_98300,
	},
	{
		.callback = dmi_matched,
		.ident = "Lenovo Ideapad S205",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_MATCH(DMI_PRODUCT_NAME, "10382LG"),
		},
		.driver_data = &quirk_lenovo_ideapad_s205,
	},
	{
		.callback = dmi_matched,
		.ident = "Lenovo Ideapad S205 (Brazos)",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_MATCH(DMI_PRODUCT_NAME, "Brazos"),
		},
		.driver_data = &quirk_lenovo_ideapad_s205,
	},
	{
		.callback = dmi_matched,
		.ident = "Lenovo 3000 N200",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_MATCH(DMI_PRODUCT_NAME, "0687A31"),
		},
		.driver_data = &quirk_fujitsu_amilo_li_1718,
	},
	{
		.callback = dmi_matched,
		.ident = "Lenovo Ideapad S205-10382JG",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_MATCH(DMI_PRODUCT_NAME, "10382JG"),
		},
		.driver_data = &quirk_lenovo_ideapad_s205,
	},
	{
		.callback = dmi_matched,
		.ident = "Lenovo Ideapad S205-1038DPG",
		.matches = {
			DMI_MATCH(DMI_SYS_VENDOR, "LENOVO"),
			DMI_MATCH(DMI_PRODUCT_NAME, "1038DPG"),
		},
		.driver_data = &quirk_lenovo_ideapad_s205,
	},
	{}
};
#if RTLNX_VER_MIN(6, 14, 0)
static struct device *platform_profile_device;
#else
static struct platform_profile_handler platform_profile_handler;
#endif
static bool platform_profile_support;

/*
 * The profile used before turbo mode. This variable is needed for
 * returning from turbo mode when the mode key is in toggle mode.
 */
static int last_non_turbo_profile = INT_MIN;

/*
 * The profile used before turbo mode. This variable is needed for
 * returning from turbo mode when the mode key is in toggle mode.
 */
static int last_non_turbo_profile;

/* The most performant supported profile */
static int acer_predator_v4_max_perf;

enum acer_predator_v4_thermal_profile_ec {
	ACER_PREDATOR_V4_THERMAL_PROFILE_ECO = 0x04,
	ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO = 0x03,
	ACER_PREDATOR_V4_THERMAL_PROFILE_PERFORMANCE = 0x02,
	ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET = 0x01,
	ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED = 0x00,
};

enum acer_predator_v4_thermal_profile_wmi {
	ACER_PREDATOR_V4_THERMAL_PROFILE_ECO_WMI = 0x060B,
	ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI = 0x050B,
	ACER_PREDATOR_V4_THERMAL_PROFILE_PERFORMANCE_WMI = 0x040B,
	ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET_WMI = 0x0B,
	ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI = 0x010B,
};

/*
 * Raw profile indices as the WMI interface numbers them - the high byte of the
 * *_WMI command values just above, and the same values upstream acer-wmi uses
 * in its enum acer_predator_v4_thermal_profile.
 *
 * This is NOT the EC numbering: the EC offset counts 0..4 in a different order.
 * Both exist because both interfaces exist, and the profile they name is only
 * the same profile after the right one is used for the right transport.
 */
enum acer_predator_v4_thermal_profile_wmi_index {
	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_QUIET	 = 0x00,
	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_BALANCED	 = 0x01,
	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_PERFORMANCE = 0x04,
	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_TURBO	 = 0x05,
	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_ECO	 = 0x06,
};

/*
 * Which numbering platform_profile speaks, chosen by which transport it uses:
 * WMI from 6.14 on (WMID_gaming_{get,set}_misc_setting), the EC offset before
 * that. Reading a WMI value and comparing it against EC constants is how the
 * supported-profiles bitmask ended up half-decoded and the names ended up
 * attached to the wrong power levels.
 */
#if RTLNX_VER_MIN(6, 14, 0)
#define ACER_PP_QUIET		ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_QUIET
#define ACER_PP_BALANCED	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_BALANCED
#define ACER_PP_PERFORMANCE	ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_PERFORMANCE
#define ACER_PP_TURBO		ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_TURBO
#define ACER_PP_ECO		ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_ECO
#else
#define ACER_PP_QUIET		ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET
#define ACER_PP_BALANCED	ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED
#define ACER_PP_PERFORMANCE	ACER_PREDATOR_V4_THERMAL_PROFILE_PERFORMANCE
#define ACER_PP_TURBO		ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO
#define ACER_PP_ECO		ACER_PREDATOR_V4_THERMAL_PROFILE_ECO
#endif

/* Find which quirks are needed for a particular vendor/ model pair */
static void __init find_quirks(void)
{
	if (predator_v4) {
		quirks = &quirk_acer_predator_v4;
	} else if (!force_series) {
		dmi_check_system(acer_quirks);
		dmi_check_system(non_acer_quirks);
	} else if (force_series == 2490) {
		quirks = &quirk_acer_travelmate_2490;
	}

	if (quirks == NULL)
		quirks = &quirk_unknown;

	/*
	 * enable_all: force every optional predator_v4-family feature on,
	 * regardless of DMI match. Meant as an explicit opt-in escape hatch
	 * for models with no quirk entry yet - not a default behavior change
	 * for anyone else, and every feature it turns on is WMI-gated (BIOS
	 * validates/rejects calls it doesn't understand), not a raw EC/offset
	 * write, so the failure mode on unsupported hardware is "no-op", not
	 * a bad write.
	 */
	if (enable_all) {
		pr_info("enable_all: forcing predator_v4/turbo/fan/pwm/four_zone_kb on (experimental, unquirked hardware)\n");
		quirks->predator_v4 = 1;
		quirks->turbo = 1;
		quirks->cpu_fans = 1;
		quirks->gpu_fans = 1;
		quirks->pwm = 1;
		quirks->four_zone_kb = 1;
	}
}

/*
 * General interface convenience methods
 */

static bool has_cap(u32 cap)
{
	return interface->capability & cap;
}

/*
 * AMW0 (V1) interface
 */
struct wmab_args {
	u32 eax;
	u32 ebx;
	u32 ecx;
	u32 edx;
};

struct wmab_ret {
	u32 eax;
	u32 ebx;
	u32 ecx;
	u32 edx;
	u32 eex;
};

static acpi_status wmab_execute(struct wmab_args *regbuf,
struct acpi_buffer *result)
{
	struct acpi_buffer input;
	acpi_status status;
	input.length = sizeof(struct wmab_args);
	input.pointer = (u8 *)regbuf;

	status = wmi_evaluate_method(AMW0_GUID1, 0, 1, &input, result);

	return status;
}

static acpi_status AMW0_get_u32(u32 *value, u32 cap)
{
	int err;
	u8 result;

	switch (cap) {
	case ACER_CAP_MAILLED:
		switch (quirks->mailled) {
		default:
			err = ec_read(0xA, &result);
			if (err)
				return AE_ERROR;
			*value = (result >> 7) & 0x1;
			return AE_OK;
		}
		break;
	case ACER_CAP_WIRELESS:
		switch (quirks->wireless) {
		case 1:
			err = ec_read(0x7B, &result);
			if (err)
				return AE_ERROR;
			*value = result & 0x1;
			return AE_OK;
		case 2:
			err = ec_read(0x71, &result);
			if (err)
				return AE_ERROR;
			*value = result & 0x1;
			return AE_OK;
		case 3:
			err = ec_read(0x78, &result);
			if (err)
				return AE_ERROR;
			*value = result & 0x1;
			return AE_OK;
		default:
			err = ec_read(0xA, &result);
			if (err)
				return AE_ERROR;
			*value = (result >> 2) & 0x1;
			return AE_OK;
		}
		break;
	case ACER_CAP_BLUETOOTH:
		switch (quirks->bluetooth) {
		default:
			err = ec_read(0xA, &result);
			if (err)
				return AE_ERROR;
			*value = (result >> 4) & 0x1;
			return AE_OK;
		}
		break;
	case ACER_CAP_BRIGHTNESS:
		switch (quirks->brightness) {
		default:
			err = ec_read(0x83, &result);
			if (err)
				return AE_ERROR;
			*value = result;
			return AE_OK;
		}
		break;
	default:
		return AE_ERROR;
	}
	return AE_OK;
}

static acpi_status AMW0_set_u32(u32 value, u32 cap)
{
	struct wmab_args args;

	args.eax = ACER_AMW0_WRITE;
	args.ebx = value ? (1<<8) : 0;
	args.ecx = args.edx = 0;

	switch (cap) {
	case ACER_CAP_MAILLED:
		if (value > 1)
			return AE_BAD_PARAMETER;
		args.ebx |= ACER_AMW0_MAILLED_MASK;
		break;
	case ACER_CAP_WIRELESS:
		if (value > 1)
			return AE_BAD_PARAMETER;
		args.ebx |= ACER_AMW0_WIRELESS_MASK;
		break;
	case ACER_CAP_BLUETOOTH:
		if (value > 1)
			return AE_BAD_PARAMETER;
		args.ebx |= ACER_AMW0_BLUETOOTH_MASK;
		break;
	case ACER_CAP_BRIGHTNESS:
		if (value > max_brightness)
			return AE_BAD_PARAMETER;
		switch (quirks->brightness) {
		default:
			return ec_write(0x83, value);
		}
	default:
		return AE_ERROR;
	}

	/* Actually do the set */
	return wmab_execute(&args, NULL);
}

static acpi_status __init AMW0_find_mailled(void)
{
	struct wmab_args args;
	struct wmab_ret ret;
	acpi_status status = AE_OK;
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;

	args.eax = 0x86;
	args.ebx = args.ecx = args.edx = 0;

	status = wmab_execute(&args, &out);
	if (ACPI_FAILURE(status))
		return status;

	obj = (union acpi_object *) out.pointer;
	if (obj && obj->type == ACPI_TYPE_BUFFER &&
	obj->buffer.length == sizeof(struct wmab_ret)) {
		ret = *((struct wmab_ret *) obj->buffer.pointer);
	} else {
		kfree(out.pointer);
		return AE_ERROR;
	}

	if (ret.eex & 0x1)
		interface->capability |= ACER_CAP_MAILLED;

	kfree(out.pointer);

	return AE_OK;
}

static const struct acpi_device_id norfkill_ids[] __initconst = {
	{ "VPC2004", 0},
	{ "IBM0068", 0},
	{ "LEN0068", 0},
	{ "SNY5001", 0},	/* sony-laptop in charge */
	{ "HPQ6601", 0},
	{ "", 0},
};

static int __init AMW0_set_cap_acpi_check_device(void)
{
	const struct acpi_device_id *id;

	for (id = norfkill_ids; id->id[0]; id++)
		if (acpi_dev_found(id->id))
			return true;

	return false;
}

static acpi_status __init AMW0_set_capabilities(void)
{
	struct wmab_args args;
	struct wmab_ret ret;
	acpi_status status;
	struct acpi_buffer out = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;

	/*
	 * On laptops with this strange GUID (non Acer), normal probing doesn't
	 * work.
	 */
	if (wmi_has_guid(AMW0_GUID2)) {
		if ((quirks != &quirk_unknown) ||
		    !AMW0_set_cap_acpi_check_device())
			interface->capability |= ACER_CAP_WIRELESS;
		return AE_OK;
	}

	args.eax = ACER_AMW0_WRITE;
	args.ecx = args.edx = 0;

	args.ebx = 0xa2 << 8;
	args.ebx |= ACER_AMW0_WIRELESS_MASK;

	status = wmab_execute(&args, &out);
	if (ACPI_FAILURE(status))
		return status;

	obj = out.pointer;
	if (obj && obj->type == ACPI_TYPE_BUFFER &&
	obj->buffer.length == sizeof(struct wmab_ret)) {
		ret = *((struct wmab_ret *) obj->buffer.pointer);
	} else {
		status = AE_ERROR;
		goto out;
	}

	if (ret.eax & 0x1)
		interface->capability |= ACER_CAP_WIRELESS;

	args.ebx = 2 << 8;
	args.ebx |= ACER_AMW0_BLUETOOTH_MASK;

	/*
	 * It's ok to use existing buffer for next wmab_execute call.
	 * But we need to kfree(out.pointer) if next wmab_execute fail.
	 */
	status = wmab_execute(&args, &out);
	if (ACPI_FAILURE(status))
		goto out;

	obj = (union acpi_object *) out.pointer;
	if (obj && obj->type == ACPI_TYPE_BUFFER
	&& obj->buffer.length == sizeof(struct wmab_ret)) {
		ret = *((struct wmab_ret *) obj->buffer.pointer);
	} else {
		status = AE_ERROR;
		goto out;
	}

	if (ret.eax & 0x1)
		interface->capability |= ACER_CAP_BLUETOOTH;

	/*
	 * This appears to be safe to enable, since all Wistron based laptops
	 * appear to use the same EC register for brightness, even if they
	 * differ for wireless, etc
	 */
	if (quirks->brightness >= 0)
		interface->capability |= ACER_CAP_BRIGHTNESS;

	status = AE_OK;
out:
	kfree(out.pointer);
	return status;
}

static struct wmi_interface AMW0_interface = {
	.type = ACER_AMW0,
};

static struct wmi_interface AMW0_V2_interface = {
	.type = ACER_AMW0_V2,
};

/*
 * New interface (The WMID interface)
 */
static acpi_status
WMI_execute_u32(u32 method_id, u32 in, u32 *out)
{
	struct acpi_buffer input = { (acpi_size) sizeof(u32), (void *)(&in) };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	u32 tmp = 0;
	acpi_status status;

	status = wmi_evaluate_method(WMID_GUID1, 0, method_id, &input, &result);

	if (ACPI_FAILURE(status))
		return status;

	obj = (union acpi_object *) result.pointer;
	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER &&
			(obj->buffer.length == sizeof(u32) ||
			obj->buffer.length == sizeof(u64))) {
			tmp = *((u32 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			tmp = (u32) obj->integer.value;
		}
	}

	if (out)
		*out = tmp;

	kfree(result.pointer);

	return status;
}

static acpi_status WMID_get_u32(u32 *value, u32 cap)
{
	acpi_status status;
	u8 tmp;
	u32 result, method_id = 0;

	switch (cap) {
	case ACER_CAP_WIRELESS:
		method_id = ACER_WMID_GET_WIRELESS_METHODID;
		break;
	case ACER_CAP_BLUETOOTH:
		method_id = ACER_WMID_GET_BLUETOOTH_METHODID;
		break;
	case ACER_CAP_BRIGHTNESS:
		method_id = ACER_WMID_GET_BRIGHTNESS_METHODID;
		break;
	case ACER_CAP_THREEG:
		method_id = ACER_WMID_GET_THREEG_METHODID;
		break;
	case ACER_CAP_MAILLED:
		if (quirks->mailled == 1) {
			ec_read(0x9f, &tmp);
			*value = tmp & 0x1;
			return 0;
		}
		fallthrough;
	default:
		return AE_ERROR;
	}
	status = WMI_execute_u32(method_id, 0, &result);

	if (ACPI_SUCCESS(status))
		*value = (u8)result;

	return status;
}

static acpi_status WMID_set_u32(u32 value, u32 cap)
{
	u32 method_id = 0;
	char param;

	switch (cap) {
	case ACER_CAP_BRIGHTNESS:
		if (value > max_brightness)
			return AE_BAD_PARAMETER;
		method_id = ACER_WMID_SET_BRIGHTNESS_METHODID;
		break;
	case ACER_CAP_WIRELESS:
		if (value > 1)
			return AE_BAD_PARAMETER;
		method_id = ACER_WMID_SET_WIRELESS_METHODID;
		break;
	case ACER_CAP_BLUETOOTH:
		if (value > 1)
			return AE_BAD_PARAMETER;
		method_id = ACER_WMID_SET_BLUETOOTH_METHODID;
		break;
	case ACER_CAP_THREEG:
		if (value > 1)
			return AE_BAD_PARAMETER;
		method_id = ACER_WMID_SET_THREEG_METHODID;
		break;
	case ACER_CAP_MAILLED:
		if (value > 1)
			return AE_BAD_PARAMETER;
		if (quirks->mailled == 1) {
			param = value ? 0x92 : 0x93;
			i8042_lock_chip();
			i8042_command(&param, 0x1059);
			i8042_unlock_chip();
			return 0;
		}
		break;
	default:
		return AE_ERROR;
	}
	return WMI_execute_u32(method_id, (u32)value, NULL);
}

static acpi_status wmid3_get_device_status(u32 *value, u16 device)
{
	struct wmid3_gds_return_value return_value;
	acpi_status status;
	union acpi_object *obj;
	struct wmid3_gds_get_input_param params = {
		.function_num = 0x1,
		.hotkey_number = commun_fn_key_number,
		.devices = device,
	};
	struct acpi_buffer input = {
		sizeof(struct wmid3_gds_get_input_param),
		&params
	};
	struct acpi_buffer output = { ACPI_ALLOCATE_BUFFER, NULL };

	status = wmi_evaluate_method(WMID_GUID3, 0, 0x2, &input, &output);
	if (ACPI_FAILURE(status))
		return status;

	obj = output.pointer;

	if (!obj)
		return AE_ERROR;
	else if (obj->type != ACPI_TYPE_BUFFER) {
		kfree(obj);
		return AE_ERROR;
	}
	if (obj->buffer.length != 8) {
		pr_warn("Unknown buffer length %d\n", obj->buffer.length);
		kfree(obj);
		return AE_ERROR;
	}

	return_value = *((struct wmid3_gds_return_value *)obj->buffer.pointer);
	kfree(obj);

	if (return_value.error_code || return_value.ec_return_value)
		pr_warn("Get 0x%x Device Status failed: 0x%x - 0x%x\n",
			device,
			return_value.error_code,
			return_value.ec_return_value);
	else
		*value = !!(return_value.devices & device);

	return status;
}

static acpi_status wmid_v2_get_u32(u32 *value, u32 cap)
{
	u16 device;

	switch (cap) {
	case ACER_CAP_WIRELESS:
		device = ACER_WMID3_GDS_WIRELESS;
		break;
	case ACER_CAP_BLUETOOTH:
		device = ACER_WMID3_GDS_BLUETOOTH;
		break;
	case ACER_CAP_THREEG:
		device = ACER_WMID3_GDS_THREEG;
		break;
	default:
		return AE_ERROR;
	}
	return wmid3_get_device_status(value, device);
}

static acpi_status wmid3_set_device_status(u32 value, u16 device)
{
	struct wmid3_gds_return_value return_value;
	acpi_status status;
	union acpi_object *obj;
	u16 devices;
	struct wmid3_gds_get_input_param get_params = {
		.function_num = 0x1,
		.hotkey_number = commun_fn_key_number,
		.devices = commun_func_bitmap,
	};
	struct acpi_buffer get_input = {
		sizeof(struct wmid3_gds_get_input_param),
		&get_params
	};
	struct wmid3_gds_set_input_param set_params = {
		.function_num = 0x2,
		.hotkey_number = commun_fn_key_number,
		.devices = commun_func_bitmap,
	};
	struct acpi_buffer set_input = {
		sizeof(struct wmid3_gds_set_input_param),
		&set_params
	};
	struct acpi_buffer output = { ACPI_ALLOCATE_BUFFER, NULL };
	struct acpi_buffer output2 = { ACPI_ALLOCATE_BUFFER, NULL };

	status = wmi_evaluate_method(WMID_GUID3, 0, 0x2, &get_input, &output);
	if (ACPI_FAILURE(status))
		return status;

	obj = output.pointer;

	if (!obj)
		return AE_ERROR;
	else if (obj->type != ACPI_TYPE_BUFFER) {
		kfree(obj);
		return AE_ERROR;
	}
	if (obj->buffer.length != 8) {
		pr_warn("Unknown buffer length %d\n", obj->buffer.length);
		kfree(obj);
		return AE_ERROR;
	}

	return_value = *((struct wmid3_gds_return_value *)obj->buffer.pointer);
	kfree(obj);

	if (return_value.error_code || return_value.ec_return_value) {
		pr_warn("Get Current Device Status failed: 0x%x - 0x%x\n",
			return_value.error_code,
			return_value.ec_return_value);
		return status;
	}

	devices = return_value.devices;
	set_params.devices = (value) ? (devices | device) : (devices & ~device);

	status = wmi_evaluate_method(WMID_GUID3, 0, 0x1, &set_input, &output2);
	if (ACPI_FAILURE(status))
		return status;

	obj = output2.pointer;

	if (!obj)
		return AE_ERROR;
	else if (obj->type != ACPI_TYPE_BUFFER) {
		kfree(obj);
		return AE_ERROR;
	}
	if (obj->buffer.length != 4) {
		pr_warn("Unknown buffer length %d\n", obj->buffer.length);
		kfree(obj);
		return AE_ERROR;
	}

	return_value = *((struct wmid3_gds_return_value *)obj->buffer.pointer);
	kfree(obj);

	if (return_value.error_code || return_value.ec_return_value)
		pr_warn("Set Device Status failed: 0x%x - 0x%x\n",
			return_value.error_code,
			return_value.ec_return_value);

	return status;
}

static acpi_status wmid_v2_set_u32(u32 value, u32 cap)
{
	u16 device;

	switch (cap) {
	case ACER_CAP_WIRELESS:
		device = ACER_WMID3_GDS_WIRELESS;
		break;
	case ACER_CAP_BLUETOOTH:
		device = ACER_WMID3_GDS_BLUETOOTH;
		break;
	case ACER_CAP_THREEG:
		device = ACER_WMID3_GDS_THREEG;
		break;
	default:
		return AE_ERROR;
	}
	return wmid3_set_device_status(value, device);
}

static void __init type_aa_dmi_decode(const struct dmi_header *header, void *d)
{
	struct hotkey_function_type_aa *type_aa;

	/* We are looking for OEM-specific Type AAh */
	if (header->type != 0xAA)
		return;

	has_type_aa = true;
	type_aa = (struct hotkey_function_type_aa *) header;

	pr_info("Function bitmap for Communication Button: 0x%x\n",
		type_aa->commun_func_bitmap);
	commun_func_bitmap = type_aa->commun_func_bitmap;

	if (type_aa->commun_func_bitmap & ACER_WMID3_GDS_WIRELESS)
		interface->capability |= ACER_CAP_WIRELESS;
	if (type_aa->commun_func_bitmap & ACER_WMID3_GDS_THREEG)
		interface->capability |= ACER_CAP_THREEG;
	if (type_aa->commun_func_bitmap & ACER_WMID3_GDS_BLUETOOTH)
		interface->capability |= ACER_CAP_BLUETOOTH;
	if (type_aa->commun_func_bitmap & ACER_WMID3_GDS_RFBTN)
		commun_func_bitmap &= ~ACER_WMID3_GDS_RFBTN;

	commun_fn_key_number = type_aa->commun_fn_key_number;
}

static acpi_status __init WMID_set_capabilities(void)
{
	struct acpi_buffer out = {ACPI_ALLOCATE_BUFFER, NULL};
	union acpi_object *obj;
	acpi_status status;
	u32 devices;

	status = wmi_query_block(WMID_GUID2, 0, &out);
	if (ACPI_FAILURE(status))
		return status;

	obj = (union acpi_object *) out.pointer;
	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER &&
			(obj->buffer.length == sizeof(u32) ||
			obj->buffer.length == sizeof(u64))) {
			devices = *((u32 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			devices = (u32) obj->integer.value;
		} else {
			kfree(out.pointer);
			return AE_ERROR;
		}
	} else {
		kfree(out.pointer);
		return AE_ERROR;
	}

	pr_info("Function bitmap for Communication Device: 0x%x\n", devices);
	if (devices & 0x07)
		interface->capability |= ACER_CAP_WIRELESS;
	if (devices & 0x40)
		interface->capability |= ACER_CAP_THREEG;
	if (devices & 0x10)
		interface->capability |= ACER_CAP_BLUETOOTH;

	if (!(devices & 0x20))
		max_brightness = 0x9;

	kfree(out.pointer);
	return status;
}

static struct wmi_interface wmid_interface = {
	.type = ACER_WMID,
};

static struct wmi_interface wmid_v2_interface = {
	.type = ACER_WMID_v2,
};

/*
 * WMID Gaming interface
 */

static struct wmi_interface wmid_gaming_interface = {
	.type = ACER_WMID_GAMING
};

static acpi_status
WMI_gaming_execute_u8_array(u32 method_id, u8 array[], size_t array_size, u32 *out)
{
	struct acpi_buffer input = { (acpi_size) array_size, (void *)(array) };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	u32 tmp = 0;
	acpi_status status;

	status = wmi_evaluate_method(WMID_GUID4, 0, method_id, &input, &result);

	if (ACPI_FAILURE(status))
		return status;

	obj = (union acpi_object *) result.pointer;
	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER &&
			(obj->buffer.length == sizeof(u32) ||
			obj->buffer.length == sizeof(u64))) {
			tmp = *((u32 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			tmp = (u32) obj->integer.value;
		}
	}

	if (out)
		*out = tmp;

	kfree(result.pointer);

	return status;
}


static acpi_status
WMI_gaming_execute_u64(u32 method_id, u64 in, u64 *out)
{
	struct acpi_buffer input = { (acpi_size) sizeof(u64), (void *)(&in) };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	u64 tmp = 0;
	acpi_status status;

	status = wmi_evaluate_method(WMID_GUID4, 0, method_id, &input, &result);

	if (ACPI_FAILURE(status))
		return status;
	obj = (union acpi_object *) result.pointer;

	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER) {
			if (obj->buffer.length == sizeof(u32))
				tmp = *((u32 *) obj->buffer.pointer);
			else if (obj->buffer.length == sizeof(u64))
				tmp = *((u64 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			tmp = (u64) obj->integer.value;
		}
	}

	if (out)
		*out = tmp;

	kfree(result.pointer);

	return status;
}
/*
 * Used to live behind RTLNX_VER_MIN(6, 14, 0) because its only caller was the
 * PWM fan control, which does need that kernel. The helper itself only uses
 * wmi_evaluate_method + acpi_buffer, available on every supported kernel, and
 * the thermal-profile attributes below need it too - so it is unconditional now.
 */
static int WMI_gaming_execute_u32_u64(u32 method_id, u32 in, u64 *out)
{
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	struct acpi_buffer input = {
		.length = sizeof(in),
		.pointer = &in,
	};
	union acpi_object *obj;
	acpi_status status;
	int ret = 0;

	status = wmi_evaluate_method(WMID_GUID4, 0, method_id, &input, &result);
	if (ACPI_FAILURE(status))
		return -EIO;

	obj = result.pointer;
	/*
	 * A success status with no result object must not read as success: the
	 * caller's output variable is left untouched, and callers declare it
	 * uninitialized (WMID_gaming_get_misc_setting). That used to surface
	 * only through the PWM fan path; it now backs the world-readable
	 * thermal_profile attributes, where it would publish a stack byte as the
	 * active profile - and fabricate the supported bitmask at probe.
	 *
	 * WMI_gaming_execute_u64() above avoids this by writing a zeroed local
	 * unconditionally; reporting the failure is better still, since a caller
	 * can tell the difference.
	 */
	if (!obj || !out) {
		ret = -ENOMSG;
	} else {
		switch (obj->type) {
		case ACPI_TYPE_INTEGER:
			*out = obj->integer.value;
			break;
		case ACPI_TYPE_BUFFER:
			/*
			 * The NULL check is defensive: a buffer object with a
			 * length but no pointer would be a malformed DSDT
			 * response, not anything a user can arrange. It is here
			 * because the reach of this function changed - it used
			 * to compile in only on 6.14+ and serve the PWM fan
			 * path, and now backs the world-readable thermal_profile
			 * attributes on every supported kernel, so a bad
			 * response would turn a plain sysfs read into an oops.
			 */
			if (obj->buffer.length < sizeof(*out) || !obj->buffer.pointer)
				ret = -ENOMSG;
			else
				*out = get_unaligned_le64(obj->buffer.pointer);

			break;
		default:
			ret = -ENOMSG;
			break;
		}
	}

	kfree(obj);

	return ret;
}

static acpi_status WMID_gaming_set_u64(u64 value, u32 cap)
{
	u32 method_id = 0;

	if (!(interface->capability & cap))
		return AE_BAD_PARAMETER;

	switch (cap) {
	case ACER_CAP_TURBO_LED:
		method_id = ACER_WMID_SET_GAMING_LED_METHODID;
		break;
	case ACER_CAP_TURBO_FAN:
		method_id = ACER_WMID_SET_GAMING_FAN_BEHAVIOR;
		break;
	case ACER_CAP_TURBO_OC:
		method_id = ACER_WMID_SET_GAMING_MISC_SETTING_METHODID;
		break;
	case ACER_CAP_GAMINGKB_STATIC:
		method_id = ACER_WMID_SET_GAMING_STATIC_LED_METHODID;
		return WMI_gaming_execute_u64(method_id, value, NULL);
	default:
		return AE_BAD_PARAMETER;
	}

	return WMI_gaming_execute_u64(method_id, value, NULL);
}

static acpi_status WMID_gaming_set_u8_array(u8 array[], size_t array_size, u32 cap)
{
	u32 method_id = 0;

	switch (cap) {
	case ACER_CAP_GAMINGKB:
		if (array_size != GAMING_KBBL_CONFIG_LEN)
			return AE_BAD_PARAMETER;
		method_id = ACER_WMID_SET_GAMINGKBBL_METHODID;
		break;
	default:
		return AE_ERROR;
	}
	return WMI_gaming_execute_u8_array(method_id, array, array_size, NULL);
}

static acpi_status WMID_gaming_get_u64(u64 *value, u32 cap)
{
	acpi_status status;
	u64 result;
	u64 input;
	u32 method_id;

	if (!(interface->capability & cap))
		return AE_BAD_PARAMETER;

	switch (cap) {
	case ACER_CAP_TURBO_LED:
		method_id = ACER_WMID_GET_GAMING_LED_METHODID;
		input = 0x1;
		break;
	default:
		return AE_BAD_PARAMETER;
	}
	status = WMI_gaming_execute_u64(method_id, input, &result);
	if (ACPI_SUCCESS(status))
		*value = (u64) result;

	return status;
}

static void WMID_gaming_set_fan_mode(u8 fan_mode)
{
	/* fan_mode = 1 is used for auto, fan_mode = 2 used for turbo*/
	u64 gpu_fan_config1 = 0, gpu_fan_config2 = 0;
	int i;

	if (quirks->cpu_fans > 0)
		gpu_fan_config2 |= 1;
	for (i = 0; i < (quirks->cpu_fans + quirks->gpu_fans); ++i)
		gpu_fan_config2 |= 1 << (i + 1);
	for (i = 0; i < quirks->gpu_fans; ++i)
		gpu_fan_config2 |= 1 << (i + 3);
	if (quirks->cpu_fans > 0)
		gpu_fan_config1 |= fan_mode;
	for (i = 0; i < (quirks->cpu_fans + quirks->gpu_fans); ++i)
		gpu_fan_config1 |= fan_mode << (2 * i + 2);
	for (i = 0; i < quirks->gpu_fans; ++i)
		gpu_fan_config1 |= fan_mode << (2 * i + 6);
	WMID_gaming_set_u64(gpu_fan_config2 | gpu_fan_config1 << 16, ACER_CAP_TURBO_FAN);
}

/*
 * Reading the fan behavior (method 15) only needs wmi_evaluate_method and
 * FIELD_GET, like WMI_gaming_execute_u32_u64() above, so it is built on every
 * kernel: the read-only fan_behavior attribute uses it below 6.14 too. The
 * write side (method 14) and the fan speed methods stay with the PWM path.
 */
static int WMID_gaming_get_fan_behavior_raw(u16 fan_bitmap, u64 *result)
{
	acpi_status status;
	u32 input = 0;

	input |= FIELD_PREP(ACER_GAMING_FAN_BEHAVIOR_ID_MASK, fan_bitmap);
	status = WMI_gaming_execute_u32_u64(ACER_WMID_GET_GAMING_FAN_BEHAVIOR_METHODID, input,
					    result);
	if (ACPI_FAILURE(status))
		return -EIO;

	if (FIELD_GET(ACER_GAMING_FAN_BEHAVIOR_STATUS_MASK, *result))
		return -EIO;

	return 0;
}

static int WMID_gaming_get_fan_behavior(u16 fan_bitmap, enum acer_wmi_gaming_fan_mode *mode)
{
	u64 result;
	int value;
	int err;

	err = WMID_gaming_get_fan_behavior_raw(fan_bitmap, &result);
	if (err)
		return err;

	if (fan_bitmap & ACER_GAMING_FAN_BEHAVIOR_CPU)
		value = FIELD_GET(ACER_GAMING_FAN_BEHAVIOR_GET_CPU_MODE_MASK, result);
	else if (fan_bitmap & ACER_GAMING_FAN_BEHAVIOR_GPU)
		value = FIELD_GET(ACER_GAMING_FAN_BEHAVIOR_GET_GPU_MODE_MASK, result);
	else
		return -EINVAL;

	if (value < ACER_WMID_FAN_MODE_AUTO || value > ACER_WMID_FAN_MODE_CUSTOM)
		return -ENXIO;

	*mode = value;

	return 0;
}

/*
 * PWM fan control via WMI gaming methods (ported from mainline acer-wmi).
 * Uses methods 14-17. Safe: pure WMI, no raw EC writes.
 * Requires WMI_gaming_execute_u32_u64 (kernel >= 6.14). On older kernels PWM
 * is not exposed and behavior is identical to before (no regression).
 */
#if RTLNX_VER_MIN(6, 14, 0)
static int WMID_gaming_set_fan_behavior(u16 fan_bitmap, enum acer_wmi_gaming_fan_mode mode)
{
	acpi_status status;
	u64 input = 0;
	u64 result;

	input |= FIELD_PREP(ACER_GAMING_FAN_BEHAVIOR_ID_MASK, fan_bitmap);

	if (fan_bitmap & ACER_GAMING_FAN_BEHAVIOR_CPU)
		input |= FIELD_PREP(ACER_GAMING_FAN_BEHAVIOR_SET_CPU_MODE_MASK, mode);

	if (fan_bitmap & ACER_GAMING_FAN_BEHAVIOR_GPU)
		input |= FIELD_PREP(ACER_GAMING_FAN_BEHAVIOR_SET_GPU_MODE_MASK, mode);

	status = WMI_gaming_execute_u64(ACER_WMID_SET_GAMING_FAN_BEHAVIOR_METHODID, input,
					&result);
	if (ACPI_FAILURE(status))
		return -EIO;

	if (FIELD_GET(ACER_GAMING_FAN_BEHAVIOR_STATUS_MASK, result))
		return -EIO;

	return 0;
}

static int WMID_gaming_set_gaming_fan_speed(u8 fan, u8 speed)
{
	acpi_status status;
	u64 input = 0;
	u64 result;

	if (speed > 100)
		return -EINVAL;

	input |= FIELD_PREP(ACER_GAMING_FAN_SPEED_ID_MASK, fan);
	input |= FIELD_PREP(ACER_GAMING_FAN_SPEED_VALUE_MASK, speed);

	status = WMI_gaming_execute_u64(ACER_WMID_SET_GAMING_FAN_SPEED_METHODID, input, &result);
	if (ACPI_FAILURE(status))
		return -EIO;

	switch (FIELD_GET(ACER_GAMING_FAN_SPEED_STATUS_MASK, result)) {
	case 0x00:
		return 0;
	case 0x01:
		return -ENODEV;
	case 0x02:
		return -EINVAL;
	default:
		return -ENXIO;
	}
}

static int WMID_gaming_get_gaming_fan_speed(u8 fan, u8 *speed)
{
	acpi_status status;
	u32 input = 0;
	u64 result;

	input |= FIELD_PREP(ACER_GAMING_FAN_SPEED_ID_MASK, fan);

	status = WMI_gaming_execute_u32_u64(ACER_WMID_GET_GAMING_FAN_SPEED_METHODID, input,
					    &result);
	if (ACPI_FAILURE(status))
		return -EIO;

	if (FIELD_GET(ACER_GAMING_FAN_SPEED_STATUS_MASK, result))
		return -ENODEV;

	*speed = FIELD_GET(ACER_GAMING_FAN_SPEED_VALUE_MASK, result);

	return 0;
}
#endif /* RTLNX_VER_MIN(6, 14, 0) — PWM fan control */

static int WMID_gaming_set_misc_setting(enum acer_wmi_gaming_misc_setting setting, u8 value)
{
	acpi_status status;
	u64 input = 0;
	u64 result;

	input |= FIELD_PREP(ACER_GAMING_MISC_SETTING_INDEX_MASK, setting);
	input |= FIELD_PREP(ACER_GAMING_MISC_SETTING_VALUE_MASK, value);

	status = WMI_gaming_execute_u64(ACER_WMID_SET_GAMING_MISC_SETTING_METHODID, input, &result);
	if (ACPI_FAILURE(status))
		return -EIO;

	/* The return status must be zero for the operation to have succeeded */
	if (FIELD_GET(ACER_GAMING_MISC_SETTING_STATUS_MASK, result))
		return -EIO;

	return 0;
}

/* Unconditional for the same reason as WMI_gaming_execute_u32_u64 above. */
static int WMID_gaming_get_misc_setting(enum acer_wmi_gaming_misc_setting setting, u8 *value)
{
	u64 input = 0;
	u64 result;
	int ret;

	input |= FIELD_PREP(ACER_GAMING_MISC_SETTING_INDEX_MASK, setting);

	ret = WMI_gaming_execute_u32_u64(ACER_WMID_GET_GAMING_MISC_SETTING_METHODID, input,
					 &result);
	if (ret < 0)
		return ret;

	/* The return status must be zero for the operation to have succeeded */
	if (FIELD_GET(ACER_GAMING_MISC_SETTING_STATUS_MASK, result))
		return -EIO;

	*value = FIELD_GET(ACER_GAMING_MISC_SETTING_VALUE_MASK, result);

	return 0;
}

/*
 * Generic Device (interface-independent)
 */

static acpi_status get_u32(u32 *value, u32 cap)
{
	acpi_status status = AE_ERROR;

	switch (interface->type) {
	case ACER_AMW0:
		status = AMW0_get_u32(value, cap);
		break;
	case ACER_AMW0_V2:
		if (cap == ACER_CAP_MAILLED) {
			status = AMW0_get_u32(value, cap);
			break;
		}
		fallthrough;
	case ACER_WMID:
		status = WMID_get_u32(value, cap);
		break;
	case ACER_WMID_v2:
		if (cap & (ACER_CAP_WIRELESS |
			   ACER_CAP_BLUETOOTH |
			   ACER_CAP_THREEG))
			status = wmid_v2_get_u32(value, cap);
		else if (wmi_has_guid(WMID_GUID2))
			status = WMID_get_u32(value, cap);
		break;
	}

	return status;
}

static acpi_status set_u32(u32 value, u32 cap)
{
	acpi_status status;

	if (interface->capability & cap) {
		switch (interface->type) {
		case ACER_AMW0:
			return AMW0_set_u32(value, cap);
		case ACER_AMW0_V2:
			if (cap == ACER_CAP_MAILLED)
				return AMW0_set_u32(value, cap);

			/*
			 * On some models, some WMID methods don't toggle
			 * properly. For those cases, we want to run the AMW0
			 * method afterwards to be certain we've really toggled
			 * the device state.
			 */
			if (cap == ACER_CAP_WIRELESS ||
				cap == ACER_CAP_BLUETOOTH) {
				status = WMID_set_u32(value, cap);
				if (ACPI_FAILURE(status))
					return status;

				return AMW0_set_u32(value, cap);
			}
			fallthrough;
		case ACER_WMID:
			return WMID_set_u32(value, cap);
		case ACER_WMID_v2:
			if (cap & (ACER_CAP_WIRELESS |
				   ACER_CAP_BLUETOOTH |
				   ACER_CAP_THREEG))
				return wmid_v2_set_u32(value, cap);
			else if (wmi_has_guid(WMID_GUID2))
				return WMID_set_u32(value, cap);
			fallthrough;
		default:
			return AE_BAD_PARAMETER;
		}
	}
	return AE_BAD_PARAMETER;
}

static acpi_status set_u8_array(u8 array[], size_t array_size, u32 cap)
{
	acpi_status status;

	if (interface->capability & cap) {
		switch (interface->type) {
		default:
			return AE_BAD_PARAMETER;
		}
	} else if (gaming_interface->capability & cap) {
		switch (gaming_interface->type) {
		case ACER_WMID_GAMING:
			status = WMID_gaming_set_u8_array(array, array_size, cap);
			if (ACPI_FAILURE(status))
				return status;
			fallthrough;
		default:
			return AE_BAD_PARAMETER;
		}
	}
	return AE_BAD_PARAMETER;
}

static void __init acer_commandline_init(void)
{
	/*
	 * These will all fail silently if the value given is invalid, or the
	 * capability isn't available on the given interface
	 */
	if (mailled >= 0)
		set_u32(mailled, ACER_CAP_MAILLED);
	if (!has_type_aa && threeg >= 0)
		set_u32(threeg, ACER_CAP_THREEG);
	if (brightness >= 0)
		set_u32(brightness, ACER_CAP_BRIGHTNESS);
}

/*
 * LED device (Mail LED only, no other LEDs known yet)
 */
static void mail_led_set(struct led_classdev *led_cdev,
enum led_brightness value)
{
	set_u32(value, ACER_CAP_MAILLED);
}

static struct led_classdev mail_led = {
	.name = "acer-wmi::mail",
	.brightness_set = mail_led_set,
};

static int acer_led_init(struct device *dev)
{
	return led_classdev_register(dev, &mail_led);
}

static void acer_led_exit(void)
{
	set_u32(LED_OFF, ACER_CAP_MAILLED);
	led_classdev_unregister(&mail_led);
}

/*
 * Per-zone light bar (PH16-71).
 *
 * Method 20 sets the bar's mode, speed, brightness and direction, but the
 * firmware copies its one colour into all three zones. Other BIOS WMI
 * methods on the same GUID reach the zones one at a time (BIOS V1.18,
 * hardware-tested), so this needs no raw EC access:
 *   20 SetGamingKBBacklight
 *        [mode, speed, brightness, 0, direction, R, G, B, 0x03, 0x02, 0...]
 *        byte 9 0x02 is the bar; static is mode 0xFF
 *   21 GetGamingKBBacklight, input 2 (the bar)
 *        -> [status, mode, speed, brightness, x, direction, R, G, B, ...]
 *        static reads back as mode 0; the colour is the left zone's
 *   6  SetGamingRgbKb [0, R, G, B, 0x08, zone, 0, 0]: one zone's colour
 *   7  GetGamingRgbKb [0, 0x08, zone, 0] -> [status, R, G, B, ...]
 *   2  SetGamingLED sub-function 4: mask 0x0010 in bytes 0-1, byte 9 two
 *        bits per zone (01 on, 00 off), left bits 0-1, middle 2-3, right
 *        4-5, rest zero. A zone turned off stays off through method 20.
 *   4  GetGamingLED, input 0x10 -> byte 9 = 0xc0 | those two-bit fields
 * where zone is 1 left, 2 middle, 4 right, and 0x08 selects the bar (with
 * 0 in byte 0, method 6 leaves the keyboard zones alone). Every reply
 * starts with a status byte, 0 on success.
 *
 * One 16-byte frame, the same for write and read:
 *   0 mode (0..7, 0 static)  1 speed (0..5)  2 brightness (0..100)
 *   3 direction (1..2)  4..6 left RGB  7..9 middle RGB  10..12 right RGB
 *   13 zones_off (bit 0 left, bit 1 middle, bit 2 right; 0 = all on)
 *   14..15 zero
 * A write sends method 20, then method 6 for each zone, then method 2 when
 * the zone on/off state differs from the last one this driver sent. A read
 * uses method 21, method 7 for each zone and method 4. Any failed call or
 * non-zero status makes the write or read fail with -EIO.
 *
 * Each of those calls is an SMM call, which stalls every core, so a 16-byte
 * write or a read that reaches the firmware starts at least
 * LIGHTBAR_WMI_GAP_MS after the last one ended: the writer or reader waits
 * for that, nothing is refused or dropped. A read within LIGHTBAR_READ_KEEP_MS
 * of the last one, with no write in between, is answered from that read, so
 * reading the frame a byte at a time makes one set of calls, not sixteen.
 * The node is 0660 root:root: only root, and a user a udev rule grants an
 * ACL (uaccess, for the active session), can open it.
 *
 * For animation the node also takes a direct colour frame, which makes none:
 *   a 9-byte write, left RGB, middle RGB, right RGB
 * It goes straight into the EC's shared-memory window ERM2 (a SystemMemory
 * OperationRegion in the DSDT; method 6 writes the same bytes from SMM):
 * the zone colours at 0x73-0x7b, then bit 6 (0x40) of 0x4b, read-modify-
 * write, which tells the EC to apply them. The EC clears that bit when it
 * has (65-106 ms on BIOS V1.18; it polls about every 100 ms). A direct frame
 * never waits: while the bit from the previous frame is still set it fails
 * at once with -EBUSY, writing nothing, and the caller sends its next frame
 * later. Mode, speed, brightness and the zone on/off state are left as the
 * last 16-byte frame set them, so a 16-byte frame sets those up before
 * direct frames follow.
 *
 * The direct route is on only for a quirk that names the window, and only
 * when a probe at load proves the mapping is that window: the three zone
 * colours read in it equal what method 7 returns for each zone, then
 * method 6 sets each zone to a distinctive probe colour and the window must
 * hold exactly those nine bytes, then method 6 puts the colours read first
 * back (the bar shows the probe colours for that moment). A passive compare
 * alone can match by chance (a black or white bar against memory that
 * reads all zeros or all ones). Any failed call or mismatch, the restore
 * included, leaves the route off for the module's life, and a direct frame
 * then fails with -EOPNOTSUPP; it never falls back to WMI. The device
 * attribute direct_route (/sys/class/acer-lightbar/acer-lightbar-0/
 * direct_route) reads 1 when it is on, 0 when it is off.
 *
 * Gated to the PH16-71 quirk and to WMID_GUID4, and created only when a
 * method-7 query of the left zone succeeds at load.
 */
#define LIGHTBAR_FRAME_LEN	16
#define LIGHTBAR_ZONES		3
#define LIGHTBAR_ZONES_OFF_MASK	0x07
#define LIGHTBAR_KBBL_STATIC	0xFF	/* method 20 mode byte for static */
#define LIGHTBAR_KBBL_TARGET	0x02	/* method 20 byte 9: the light bar */
#define LIGHTBAR_RGB_KB_BAR	0x08	/* method 6/7: address the bar */
#define LIGHTBAR_LED_LEN	12	/* method 2 input */
#define LIGHTBAR_LED_ZONES	0x10	/* methods 2/4: sub-function 4 */
#define LIGHTBAR_LED_ZONES_BYTE	9
#define LIGHTBAR_GET_CHANNEL	2	/* method 21 input: the light bar */
#define LIGHTBAR_CHR		"acer-lightbar"
#define LIGHTBAR_COLOURS_LEN	9	/* direct frame: three zones' RGB */
#define LIGHTBAR_ERM2_LEN	0x100
#define ERM2_APPLY		0x4b
#define ERM2_APPLY_LIGHTBAR	0x40
#define ERM2_ZONE_RGB		0x73

/*
 * Held around a whole light bar frame here (methods 20, 6 and 2, or a
 * direct colour frame) and around each method-20 frame gkbbl_drv_write
 * sends, so a frame written to /dev/acer-gkbbl-0 cannot land in the middle
 * of a per-zone write, and no two writers read-modify-write ERM2 0x4b at
 * once.
 */
static DEFINE_MUTEX(lightbar_lock);
/*
 * ERM2, mapped while the direct route is on, else NULL. Set at load before
 * the node exists; cleared under lightbar_lock, and unmapped, after the node
 * is gone (lightbar_direct_exit).
 */
static void __iomem *lightbar_erm2;
/*
 * Method-2 zone byte this driver last sent successfully, under
 * lightbar_lock. -1 is never a valid byte, so the first write after load,
 * and after every resume or hibernate restore (acer_resume), sends it.
 */
static int lightbar_zones_sent = -1;
static struct class *lightbar_class;
static struct cdev lightbar_cdev;
static dev_t lightbar_devt;
/*
 * Pacing of the SMM calls (see above), all under lightbar_lock: when the
 * next firmware frame or read may start, and the last read's frame and
 * when it was taken. lightbar_read_valid is cleared by every write and by
 * acer_resume.
 */
#define LIGHTBAR_WMI_GAP_MS	20
#define LIGHTBAR_READ_KEEP_MS	100
static ktime_t lightbar_wmi_next;
static u8 lightbar_read_frame[LIGHTBAR_FRAME_LEN];
static ktime_t lightbar_read_at;
static bool lightbar_read_valid;

/* Waits until a firmware frame or read may start; lightbar_lock held. */
static void lightbar_pace(void)
{
	s64 wait = ktime_ms_delta(lightbar_wmi_next, ktime_get());

	if (wait > 0)
		msleep(wait);
}

/* A firmware frame or read has just ended; lightbar_lock held. */
static void lightbar_paced(void)
{
	lightbar_wmi_next = ktime_add_ms(ktime_get(), LIGHTBAR_WMI_GAP_MS);
}

/*
 * Logs why a light bar WMI call failed. At run time (probe NULL) that is a
 * ratelimited warning; during the init probe it is one info line ending in
 * the probe's outcome.
 */
#define lightbar_wmi_fail(probe, fmt, ...)				\
	do {								\
		if (probe)						\
			pr_info("light bar: " fmt "; %s\n",		\
				##__VA_ARGS__, probe);			\
		else							\
			pr_warn_ratelimited("light bar: " fmt "\n",	\
					    ##__VA_ARGS__);		\
	} while (0)

/*
 * Evaluates one gaming WMI method for the light bar. The reply must be a
 * buffer of at least max(out_len, 1) bytes whose status byte (byte 0) is 0;
 * when out is given it receives the first out_len bytes. Returns 0 or -EIO.
 */
static int lightbar_wmi_call(u32 method_id, const u8 *in, size_t in_len,
			     u8 *out, size_t out_len, const char *probe)
{
	struct acpi_buffer input = { (acpi_size)in_len, (void *)in };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	size_t need = max_t(size_t, out_len, 1);
	union acpi_object *obj;
	acpi_status status;
	int err = -EIO;

	status = wmi_evaluate_method(WMID_GUID4, 0, method_id, &input, &result);
	if (ACPI_FAILURE(status)) {
		lightbar_wmi_fail(probe, "WMI method %u failed: %s",
				  method_id, acpi_format_exception(status));
		return -EIO;
	}

	obj = result.pointer;
	if (!obj || obj->type != ACPI_TYPE_BUFFER || !obj->buffer.pointer ||
	    obj->buffer.length < need) {
		lightbar_wmi_fail(probe,
				  "WMI method %u returned no usable buffer (object type %u, length %u, need %zu)",
				  method_id, obj ? obj->type : ACPI_TYPE_ANY,
				  obj && obj->type == ACPI_TYPE_BUFFER ?
					obj->buffer.length : 0,
				  need);
	} else if (obj->buffer.pointer[0]) {
		lightbar_wmi_fail(probe, "WMI method %u returned status %u",
				  method_id, obj->buffer.pointer[0]);
	} else {
		if (out)
			memcpy(out, obj->buffer.pointer, out_len);
		err = 0;
	}
	kfree(result.pointer);
	return err;
}

static int lightbar_wmi(u32 method_id, const u8 *in, size_t in_len,
			u8 *out, size_t out_len)
{
	return lightbar_wmi_call(method_id, in, in_len, out, out_len, NULL);
}

/*
 * Method 6 for one bar zone: zone (0 left, 1 middle, 2 right) to rgb. probe
 * as for lightbar_wmi_call.
 */
static int lightbar_set_zone(int zone, const u8 *rgb, const char *probe)
{
	u8 in[8] = { 0, rgb[0], rgb[1], rgb[2],
		     LIGHTBAR_RGB_KB_BAR, BIT(zone), 0, 0 };

	return lightbar_wmi_call(ACER_WMID_SET_GAMING_STATIC_LED_METHODID,
				 in, sizeof(in), NULL, 0, probe);
}

/*
 * A direct colour frame (see above): the nine zone colour bytes into ERM2,
 * then the apply bit, or -EBUSY if the EC has not taken the previous frame
 * yet. Nothing else in the window is written. The apply bit is set by a
 * read-modify-write of 0x4b, under lightbar_lock, which every light bar and
 * gaming keyboard writer of this driver also takes (this node,
 * /dev/acer-gkbbl-0, /dev/acer-gkbbl-static-0, resume). Not under it: the
 * turbo LED's method 2 (the turbo key), the "all zones on" method 2 sent once
 * at load (gaming_kbbl_poll_and_enable_zones), and the root-only debugfs
 * gkbbl_set probe; whether their SMM handlers touch 0x4b is not known.
 * Bit 0x20 of 0x4b is the keyboard's apply flag (method 20's SMM handler
 * sets it for a keyboard frame); the other bits are undocumented. The EC
 * itself may clear a bit between the read and the write, which the write
 * would then set again: re-reading 0x4b just before the write narrows that
 * window but cannot close it.
 */
static ssize_t lightbar_write_colours(const char __user *buf)
{
	u8 rgb[LIGHTBAR_COLOURS_LEN];
	u8 apply;
	int i, err = 0;

	if (copy_from_user(rgb, buf, sizeof(rgb)))
		return -EFAULT;

	mutex_lock(&lightbar_lock);
	if (!lightbar_erm2) {
		err = -EOPNOTSUPP;
		goto unlock;
	}
	apply = ioread8(lightbar_erm2 + ERM2_APPLY);
	if (apply & ERM2_APPLY_LIGHTBAR) {
		err = -EBUSY;
		goto unlock;
	}
	lightbar_read_valid = false;
	for (i = 0; i < LIGHTBAR_COLOURS_LEN; i++)
		iowrite8(rgb[i], lightbar_erm2 + ERM2_ZONE_RGB + i);
	iowrite8(ioread8(lightbar_erm2 + ERM2_APPLY) | ERM2_APPLY_LIGHTBAR,
		 lightbar_erm2 + ERM2_APPLY);
unlock:
	mutex_unlock(&lightbar_lock);

	return err ? err : LIGHTBAR_COLOURS_LEN;
}

static ssize_t lightbar_write(struct file *file, const char __user *buf,
			      size_t count, loff_t *offset)
{
	u8 frame[LIGHTBAR_FRAME_LEN];
	u8 kbbl[GAMING_KBBL_CONFIG_LEN] = { 0 };
	u8 led[LIGHTBAR_LED_LEN] = { 0 };
	u8 zones_on = 0;
	int i, err;

	if (count == LIGHTBAR_COLOURS_LEN)
		return lightbar_write_colours(buf);
	if (count != LIGHTBAR_FRAME_LEN)
		return -EINVAL;
	if (copy_from_user(frame, buf, LIGHTBAR_FRAME_LEN))
		return -EFAULT;
	if (frame[0] > 7 || frame[1] > 5 || frame[2] > 100 ||
	    frame[3] < 1 || frame[3] > 2 ||
	    (frame[13] & ~LIGHTBAR_ZONES_OFF_MASK) || frame[14] || frame[15])
		return -EINVAL;

	/* Method 20: [mode, speed, brightness, 0, direction, left RGB, 0x03, 0x02, 0...] */
	kbbl[0] = frame[0] ? frame[0] : LIGHTBAR_KBBL_STATIC;
	kbbl[1] = frame[1];
	kbbl[2] = frame[2];
	kbbl[4] = frame[3];
	memcpy(&kbbl[5], &frame[4], 3);
	kbbl[8] = 0x03;
	kbbl[9] = LIGHTBAR_KBBL_TARGET;

	/* Method 2 sub-function 4: 01 in a zone's two-bit field turns it on. */
	for (i = 0; i < LIGHTBAR_ZONES; i++)
		if (!(frame[13] & BIT(i)))
			zones_on |= 0x01 << (2 * i);
	led[0] = LIGHTBAR_LED_ZONES;
	led[LIGHTBAR_LED_ZONES_BYTE] = zones_on;

	mutex_lock(&lightbar_lock);
	lightbar_read_valid = false;
	lightbar_pace();
	err = lightbar_wmi(ACER_WMID_SET_GAMINGKBBL_METHODID, kbbl, sizeof(kbbl),
			   NULL, 0);
	for (i = 0; !err && i < LIGHTBAR_ZONES; i++)
		err = lightbar_set_zone(i, &frame[4 + 3 * i], NULL);
	if (!err && zones_on != lightbar_zones_sent) {
		err = lightbar_wmi(ACER_WMID_SET_GAMING_LED_METHODID, led,
				   sizeof(led), NULL, 0);
		if (!err)
			lightbar_zones_sent = zones_on;
	}
	lightbar_paced();
	mutex_unlock(&lightbar_lock);

	return err ? err : LIGHTBAR_FRAME_LEN;
}

/*
 * The frame as the firmware holds it now (methods 21, 7 x3 and 4), into
 * frame; lightbar_lock held, pacing included. 0 or -EIO.
 */
static int lightbar_read_firmware(u8 frame[LIGHTBAR_FRAME_LEN])
{
	static const u8 kbbl_in[8] = { LIGHTBAR_GET_CHANNEL };
	static const u8 led_in[8] = { LIGHTBAR_LED_ZONES };
	u8 kbbl[6], led[LIGHTBAR_LED_ZONES_BYTE + 1], zones;
	int i, err;

	memset(frame, 0, LIGHTBAR_FRAME_LEN);
	lightbar_pace();
	err = lightbar_wmi(ACER_WMID_GET_GAMINGKBBL_METHODID, kbbl_in,
			   sizeof(kbbl_in), kbbl, sizeof(kbbl));
	for (i = 0; !err && i < LIGHTBAR_ZONES; i++) {
		u8 zone_in[4] = { 0, LIGHTBAR_RGB_KB_BAR, BIT(i), 0 };
		u8 rgb[4];

		err = lightbar_wmi(ACER_WMID_GET_GAMING_RGB_KB_METHODID, zone_in,
				   sizeof(zone_in), rgb, sizeof(rgb));
		if (!err)
			memcpy(&frame[4 + 3 * i], &rgb[1], 3);
	}
	if (!err)
		err = lightbar_wmi(ACER_WMID_GET_GAMING_LED_METHODID, led_in,
				   sizeof(led_in), led, sizeof(led));
	lightbar_paced();
	if (err)
		return err;

	frame[0] = kbbl[1];
	frame[1] = kbbl[2];
	frame[2] = kbbl[3];
	frame[3] = kbbl[5];
	zones = led[LIGHTBAR_LED_ZONES_BYTE];
	for (i = 0; i < LIGHTBAR_ZONES; i++)
		if (!((zones >> (2 * i)) & 0x03))
			frame[13] |= BIT(i);
	return 0;
}

static ssize_t lightbar_read(struct file *file, char __user *buf,
			     size_t count, loff_t *offset)
{
	u8 frame[LIGHTBAR_FRAME_LEN];
	int err = 0;

	/* Past the frame (a reader looking for EOF): no firmware calls. */
	if (*offset >= LIGHTBAR_FRAME_LEN)
		return 0;

	mutex_lock(&lightbar_lock);
	if (!lightbar_read_valid ||
	    ktime_ms_delta(ktime_get(), lightbar_read_at) >= LIGHTBAR_READ_KEEP_MS) {
		lightbar_read_valid = false;
		err = lightbar_read_firmware(lightbar_read_frame);
		if (!err) {
			lightbar_read_at = ktime_get();
			lightbar_read_valid = true;
		}
	}
	if (!err)
		memcpy(frame, lightbar_read_frame, sizeof(frame));
	mutex_unlock(&lightbar_lock);
	if (err)
		return err;

	return simple_read_from_buffer(buf, count, offset, frame, LIGHTBAR_FRAME_LEN);
}

static const struct file_operations lightbar_fops = {
	.owner = THIS_MODULE,
	.read  = lightbar_read,
	.write = lightbar_write,
};

/* The direct_route attribute: see the comment above LIGHTBAR_FRAME_LEN. */
static ssize_t direct_route_show(struct device *dev,
				 struct device_attribute *attr, char *buf)
{
	return sysfs_emit(buf, "%d\n", lightbar_erm2 ? 1 : 0);
}
static DEVICE_ATTR_RO(direct_route);

static struct attribute *lightbar_attrs[] = {
	&dev_attr_direct_route.attr,
	NULL,
};
ATTRIBUTE_GROUPS(lightbar);

/*
 * 0660 root:root: no access for other users. A udev rule that tags the node
 * uaccess gives the user of the active local session an ACL.
 */
static int lightbar_dev_uevent(
#if RTLNX_VER_MIN(6, 2, 0)
const
#endif
struct device *dev, struct kobj_uevent_env *env)
{
	add_uevent_var(env, "DEVMODE=%#o", 0660);
	return 0;
}

/* The window's colour bytes for all three zones, in frame order. */
static void lightbar_read_window(void __iomem *erm2,
				 u8 rgb[LIGHTBAR_COLOURS_LEN])
{
	int i;

	for (i = 0; i < LIGHTBAR_COLOURS_LEN; i++)
		rgb[i] = ioread8(erm2 + ERM2_ZONE_RGB + i);
}

/*
 * Turns the direct route on (see the comment above LIGHTBAR_FRAME_LEN): maps
 * the window the quirk names and keeps it only when the probe described
 * there passes: the window holds what method 7 reports for each zone, then
 * exactly the probe colours method 6 sets, and the colours read first are
 * put back. Reads only the nine colour bytes of the window and writes
 * nothing to it. Otherwise logs why, once, and leaves the route off. Called
 * once at load, before the node exists, with lightbar_lock held.
 */
static void __init lightbar_direct_init(void)
{
	/* Distinctive per zone, and neither all zeros nor all ones. */
	static const u8 probe_rgb[LIGHTBAR_COLOURS_LEN] = {
		0x5a, 0xa5, 0x3c,  0x3c, 0x5a, 0xa5,  0xa5, 0x3c, 0x5a,
	};
	static const char *const off = "direct colour frames off";
	u8 saved[LIGHTBAR_COLOURS_LEN], ec[LIGHTBAR_COLOURS_LEN];
	void __iomem *erm2;
	bool ok = true;
	int i;

	if (!quirks->lightbar_erm2)
		return;
	erm2 = ioremap(quirks->lightbar_erm2, LIGHTBAR_ERM2_LEN);
	if (!erm2) {
		pr_info("light bar: could not map the EC window at %#x; direct colour frames off\n",
			quirks->lightbar_erm2);
		return;
	}

	/* What the zones show now, through WMI and in the window. */
	for (i = 0; i < LIGHTBAR_ZONES; i++) {
		u8 zone_in[4] = { 0, LIGHTBAR_RGB_KB_BAR, BIT(i), 0 };
		u8 wmi[4];

		if (lightbar_wmi_call(ACER_WMID_GET_GAMING_RGB_KB_METHODID,
				      zone_in, sizeof(zone_in), wmi, sizeof(wmi),
				      off))
			goto unmap;
		memcpy(&saved[3 * i], &wmi[1], 3);
	}
	lightbar_read_window(erm2, ec);
	if (memcmp(ec, saved, sizeof(ec))) {
		pr_info("light bar: zones are %*phN through WMI but %*phN in the EC window; direct colour frames off\n",
			LIGHTBAR_COLOURS_LEN, saved, LIGHTBAR_COLOURS_LEN, ec);
		goto unmap;
	}

	/* The probe colours through WMI must show up in the window. */
	for (i = 0; ok && i < LIGHTBAR_ZONES; i++)
		ok = !lightbar_set_zone(i, &probe_rgb[3 * i], off);
	if (ok) {
		lightbar_read_window(erm2, ec);
		if (memcmp(ec, probe_rgb, sizeof(ec))) {
			pr_info("light bar: probe colours %*phN set through WMI but %*phN in the EC window; direct colour frames off\n",
				LIGHTBAR_COLOURS_LEN, probe_rgb,
				LIGHTBAR_COLOURS_LEN, ec);
			ok = false;
		}
	}

	/* Every zone back to what it showed, whatever happened above. */
	for (i = 0; i < LIGHTBAR_ZONES; i++)
		if (lightbar_set_zone(i, &saved[3 * i], off))
			ok = false;
	if (!ok)
		goto unmap;

	lightbar_erm2 = erm2;
	return;

unmap:
	iounmap(erm2);
}

/* Turns the direct route off for good; for after the node is gone. */
static void lightbar_direct_exit(void)
{
	void __iomem *erm2;

	mutex_lock(&lightbar_lock);
	erm2 = lightbar_erm2;
	lightbar_erm2 = NULL;
	mutex_unlock(&lightbar_lock);
	if (erm2)
		iounmap(erm2);
}

static int __init lightbar_cdev_init(void)
{
	static const u8 probe_in[4] = { 0, LIGHTBAR_RGB_KB_BAR, BIT(0), 0 };
	struct device *dev;
	u8 probe_out[4];
	int err;

	/*
	 * One zone colour query (method 7, left zone) shows whether this
	 * firmware has the per-zone methods. If it fails or is refused, the
	 * node is not created and the rest of the driver loads as usual; the
	 * app then drives the bar as one colour through /dev/acer-gkbbl-0,
	 * because its per-zone capability needs this node.
	 */
	mutex_lock(&lightbar_lock);
	err = lightbar_wmi_call(ACER_WMID_GET_GAMING_RGB_KB_METHODID, probe_in,
				sizeof(probe_in), probe_out, sizeof(probe_out),
				"per-zone node not created");
	if (!err)
		lightbar_direct_init();
	mutex_unlock(&lightbar_lock);
	if (err)
		return 0;

	err = alloc_chrdev_region(&lightbar_devt, 0, 1, LIGHTBAR_CHR);
	if (err < 0)
		goto direct_off;

	#if RTLNX_VER_MIN(6, 4, 0)
		lightbar_class = class_create(LIGHTBAR_CHR);
	#else
		lightbar_class = class_create(THIS_MODULE, LIGHTBAR_CHR);
	#endif
	if (IS_ERR(lightbar_class)) {
		err = PTR_ERR(lightbar_class);
		lightbar_class = NULL;
		goto unregister;
	}
	lightbar_class->dev_uevent = lightbar_dev_uevent;

	cdev_init(&lightbar_cdev, &lightbar_fops);
	lightbar_cdev.owner = THIS_MODULE;
	err = cdev_add(&lightbar_cdev, lightbar_devt, 1);
	if (err < 0)
		goto destroy_class;

	dev = device_create_with_groups(lightbar_class, NULL, lightbar_devt,
					NULL, lightbar_groups, "%s-%d",
					LIGHTBAR_CHR, 0);
	if (IS_ERR(dev)) {
		err = PTR_ERR(dev);
		goto del_cdev;
	}

	pr_info("light bar: per-zone control on /dev/%s-0%s\n", LIGHTBAR_CHR,
		lightbar_erm2 ? ", direct colour frames on" : "");
	return 0;

del_cdev:
	cdev_del(&lightbar_cdev);
destroy_class:
	class_destroy(lightbar_class);
	lightbar_class = NULL;
unregister:
	unregister_chrdev_region(lightbar_devt, 1);
direct_off:
	lightbar_direct_exit();
	return err;
}

static void lightbar_cdev_exit(void)
{
	if (!lightbar_class)
		return;
	device_destroy(lightbar_class, lightbar_devt);
	cdev_del(&lightbar_cdev);
	class_destroy(lightbar_class);
	lightbar_class = NULL;
	unregister_chrdev_region(lightbar_devt, 1);
	lightbar_direct_exit();
}

/*
 * Keyboard RGB backlight character device handler.
 * On systems supporting Acer gaming functions, a char device
 * will be exposed to communicate with user space
 * for keyboard RGB backlight configurations.
 */

/*
 * One method-20 frame: exactly 16 bytes, else -EINVAL; a fault while
 * copying it is -EFAULT and sends nothing. Of the bytes whose legal range is
 * known, speed (byte 1) must be 0..9 and brightness (byte 2) 0..100. The
 * mode byte is not checked: the keyboard takes 0..7 and the light bar
 * 1..7, 0xFF and ids the firmware shows as static, so no one range holds.
 * Byte 0 and bytes 3..15 reach method 20 unchecked too, because their
 * legal values vary by model and caller: the app's keyboard frame sends
 * 0x08 in byte 3 for Wave and 1 in byte 9, the light bar 0x03 and 0x02 in
 * bytes 8 and 9. lightbar_write checks the bar's direction (1..2); this
 * node does not. The node's 0666 mode is upstream's.
 */
static ssize_t gkbbl_drv_write(struct file *file,
		const char __user *buf, size_t count, loff_t *offset)
{
	u8 config_buf[GAMING_KBBL_CONFIG_LEN];

	if (count != GAMING_KBBL_CONFIG_LEN)
		return -EINVAL;
	if (copy_from_user(config_buf, buf, GAMING_KBBL_CONFIG_LEN))
		return -EFAULT;
	if (config_buf[1] > 9 || config_buf[2] > 100)
		return -EINVAL;

	/* lightbar_write() sends method 20 too, as the first of a sequence of
	 * calls; the lock keeps this frame out of the middle of it. */
	mutex_lock(&lightbar_lock);
	/* A method-20 frame can change the bar: no read is answered from before it. */
	lightbar_read_valid = false;
	set_u8_array(config_buf, GAMING_KBBL_CONFIG_LEN, ACER_CAP_GAMINGKB);
	mutex_unlock(&lightbar_lock);
	return count;
}


static const struct file_operations gkbbl_dev_fops = {
		.owner      = THIS_MODULE,
		.write       = gkbbl_drv_write
};

struct gkbbl_device_data {
	struct cdev cdev;
};

static struct class *gkbbl_dev_class;
static struct gkbbl_device_data gkbbl_dev_data;

static int gkbbl_dev_uevent(
#if RTLNX_VER_MIN(6, 2, 0)
const
#endif
struct device *dev, struct kobj_uevent_env *env)
{
	add_uevent_var(env, "DEVMODE=%#o", 0666);
	return 0;
}

static int __init gaming_kbbl_cdev_init(void)
{
	dev_t dev;
	int err;

	err = alloc_chrdev_region(&dev, 0, 1, GAMING_KBBL_CHR);
	if (err < 0) {
		pr_err("Char drive registering for gaming keyboard backlight failed: %d\n", err);
		return err;
	}

	gkbbl_dynamic_dev = dev;

	#if RTLNX_VER_MIN(6, 4, 0)
		gkbbl_dev_class = class_create(GAMING_KBBL_CHR);
	#else
		gkbbl_dev_class = class_create(THIS_MODULE, GAMING_KBBL_CHR);
	#endif
	if (IS_ERR(gkbbl_dev_class)) {
		err = PTR_ERR(gkbbl_dev_class);
		pr_err("Class creation for gaming keyboard backlight failed (likely a name collision with another Acer driver, e.g. linuwu-sense): %d\n",
		       err);
		gkbbl_dev_class = NULL;
		unregister_chrdev_region(gkbbl_dynamic_dev, 1);
		return err;
	}

	gkbbl_dev_class->dev_uevent = gkbbl_dev_uevent;

	cdev_init(&gkbbl_dev_data.cdev, &gkbbl_dev_fops);
	gkbbl_dev_data.cdev.owner = THIS_MODULE;

	err = cdev_add(&gkbbl_dev_data.cdev, gkbbl_dynamic_dev, 1);
	if (err < 0) {
		pr_err("cdev_add for gaming keyboard backlight failed: %d\n", err);
		class_destroy(gkbbl_dev_class);
		gkbbl_dev_class = NULL;
		unregister_chrdev_region(gkbbl_dynamic_dev, 1);
		return err;
	}

	if (IS_ERR(device_create(gkbbl_dev_class, NULL, gkbbl_dynamic_dev, NULL, "%s-%d",
			   GAMING_KBBL_CHR,
			   GAMING_KBBL_MINOR))) {
		pr_err("device_create for gaming keyboard backlight failed\n");
		cdev_del(&gkbbl_dev_data.cdev);
		class_destroy(gkbbl_dev_class);
		gkbbl_dev_class = NULL;
		unregister_chrdev_region(gkbbl_dynamic_dev, 1);
		return -ENODEV;
	}

	return 0;
}

/*
 * Not __exit: a module load that fails after the node exists calls it too
 * (gaming_cdevs_exit), so no node outlives the module. init() already tears
 * down and NULLs the class on its own failure paths, and this NULLs it
 * after the teardown, so it runs the teardown at most once.
 */
static void gaming_kbbl_cdev_exit(void)
{
	if (!gkbbl_dev_class)
		return;

	device_destroy(gkbbl_dev_class, gkbbl_dynamic_dev);

	class_unregister(gkbbl_dev_class);
	class_destroy(gkbbl_dev_class);
	gkbbl_dev_class = NULL;
	cdev_del(&gkbbl_dev_data.cdev);

	unregister_chrdev_region(gkbbl_dynamic_dev, 1);
}


/*
 * Keyboard RGB backlight character device handler.
 * On systems supporting Acer gaming functions, a char device
 * will be exposed to communicate with user space
 * for keyboard RGB backlight configurations.
 * Similar to above, but for handling static coloring
 */


struct led_zone_set_param {
		u8 zone;
		u8 red;
		u8 green;
		u8 blue;
} __packed;

/*
 * EXPERIMENTAL (four_zone_kb quirk): some predator_v4 models (e.g. PHN16-73)
 * appear to expect the zone/color payload as a full 8-byte ACPI integer
 * argument rather than a raw 4-byte buffer. Byte layout (zone,red,green,blue)
 * is identical to led_zone_set_param; bytes 4-7 are zero padding.
 * Not verified on real hardware yet - reported not working with the 4-byte
 * form on PHN16-73 (issue #4).
 */
struct led_zone_set_param_u64 {
		u8 zone;
		u8 red;
		u8 green;
		u8 blue;
		u8 reserved[4];
} __packed;

/* gkbbl_static_drv_write's WMI calls for config_buf; lightbar_lock held. */
static ssize_t gkbbl_static_send(const u8 *config_buf, size_t count)
{
	struct led_zone_set_param set_params;
	struct led_zone_set_param_u64 set_params_u64;
	struct acpi_buffer set_input;

	if (quirks->four_zone_kb) {
		/*
		 * EXPERIMENTAL, attempt 3 (issue #4): the previous "prime with
		 * RGB=0 then write color via method 6" sequence returned AE_OK
		 * on both calls but never changed the keyboard color on real
		 * PHN16-73 hardware. Method 6 (static LED) appears to be a
		 * no-op on this generation - it is never confirmed to work here.
		 *
		 * Method 20 (dynamic backlight) IS confirmed working on this
		 * hardware (effects visibly react). The app's own "commit"
		 * call after a static zone write always zeroes the RGB bytes
		 * in that method-20 payload, on the assumption method 6 already
		 * applied the real color. New hypothesis: send the REAL color
		 * directly in the method-20 payload with mode=0 (Static)
		 * instead of zeroing it - maybe mode=0 + real RGB via method 20
		 * IS how static color works on this generation, and method 6
		 * was never the right method to begin with.
		 *
		 * Method 20 has no per-zone concept (it's a single global
		 * color/effect), so this can only set ONE color for the whole
		 * keyboard, not 4 independent zones - a real limitation, but
		 * still a large improvement over "always pulsing, nothing
		 * sticks" if it works at all. Still keeps the method 6 write
		 * below (confirmed harmless no-op) in case zone-selection state
		 * matters for some other reason.
		 *
		 * Not verified on real hardware yet (issue #4).
		 */
		u8 color_payload[GAMING_KBBL_CONFIG_LEN] = {0};
		struct acpi_buffer color_input;
		acpi_status color_status, static_status;

		color_payload[2] = 100; /* brightness */
		color_payload[5] = config_buf[1]; /* red */
		color_payload[6] = config_buf[2]; /* green */
		color_payload[7] = config_buf[3]; /* blue */
		color_payload[8] = 3;
		color_payload[9] = 1;
		color_input = (struct acpi_buffer) {
			sizeof(color_payload),
			&color_payload
		};
		color_status = wmi_evaluate_method(WMID_GUID4, 0, ACER_WMID_SET_GAMINGKBBL_METHODID, &color_input, NULL);

		set_params_u64 = (struct led_zone_set_param_u64) {
			.zone = config_buf[0],
			.red = config_buf[1],
			.green = config_buf[2],
			.blue = config_buf[3],
			.reserved = {0, 0, 0, 0},
		};
		set_input = (struct acpi_buffer) {
			sizeof(set_params_u64),
			&set_params_u64
		};
		static_status = wmi_evaluate_method(WMID_GUID4, 0, ACER_WMID_SET_GAMING_STATIC_LED_METHODID, &set_input, NULL);

		pr_info("gkbbl_static (four_zone_kb): color payload=[%02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x %02x] status=%s | static payload=[%02x %02x %02x %02x %02x %02x %02x %02x] status=%s\n",
			color_payload[0], color_payload[1], color_payload[2], color_payload[3],
			color_payload[4], color_payload[5], color_payload[6], color_payload[7],
			color_payload[8], color_payload[9], color_payload[10], color_payload[11],
			color_payload[12], color_payload[13], color_payload[14], color_payload[15],
			acpi_format_exception(color_status),
			set_params_u64.zone, set_params_u64.red, set_params_u64.green, set_params_u64.blue,
			set_params_u64.reserved[0], set_params_u64.reserved[1], set_params_u64.reserved[2], set_params_u64.reserved[3],
			acpi_format_exception(static_status));

		return count;
	}

	set_params = (struct led_zone_set_param) {
		.zone = config_buf[0],
		.red = config_buf[1],
		.green = config_buf[2],
		.blue = config_buf[3],
	};
	set_input = (struct acpi_buffer) {
		sizeof(set_params),
		&set_params
	};

	wmi_evaluate_method( WMID_GUID4, 0, ACER_WMID_SET_GAMING_STATIC_LED_METHODID, &set_input, NULL);
	return count;
}


/*
 * One static zone frame: exactly 4 bytes, else -EINVAL; a fault while
 * copying it is -EFAULT and sends nothing. The zone byte (byte 0) is not
 * checked, since which zones exist varies by model; the node's 0666 mode
 * is upstream's. Its WMI calls run under lightbar_lock, like every other
 * gaming lighting call, so none lands in the middle of a light bar frame.
 */
static ssize_t gkbbl_static_drv_write(struct file *file, const char __user *buf, size_t count, loff_t *offset)
{
	u8 config_buf[GAMING_KBBL_STATIC_CONFIG_LEN];
	ssize_t ret;

	if (count != GAMING_KBBL_STATIC_CONFIG_LEN)
		return -EINVAL;
	if (copy_from_user(config_buf, buf, GAMING_KBBL_STATIC_CONFIG_LEN))
		return -EFAULT;

	mutex_lock(&lightbar_lock);
	lightbar_read_valid = false;
	ret = gkbbl_static_send(config_buf, count);
	mutex_unlock(&lightbar_lock);
	return ret;
}

static const struct file_operations gkbbl_static_dev_fops = {
		.owner      = THIS_MODULE,
		.write       = gkbbl_static_drv_write
};

static struct class *gkbbl_static_dev_class;
static struct gkbbl_device_data gkbbl_static_dev_data;

static int gkbbl_static_dev_uevent(
#if RTLNX_VER_MIN(6, 2, 0)
const
#endif
struct device *dev, struct kobj_uevent_env *env)
{
	add_uevent_var(env, "DEVMODE=%#o", 0666);
	return 0;
}

static int __init gaming_kbbl_static_cdev_init(void)
{
	dev_t dev;
	int err;

	err = alloc_chrdev_region(&dev, 0, 1, GAMING_KBBL_STATIC_CHR);
	if (err < 0) {
		pr_err("Char drive registering for gaming keyboard static backlight failed: %d\n", err);
		return err;
	}

	gkbbl_static_dev = dev;

	#if RTLNX_VER_MIN(6, 4, 0)
		gkbbl_static_dev_class = class_create(GAMING_KBBL_STATIC_CHR);
	#else
		gkbbl_static_dev_class = class_create(THIS_MODULE, GAMING_KBBL_STATIC_CHR);
	#endif
	if (IS_ERR(gkbbl_static_dev_class)) {
		err = PTR_ERR(gkbbl_static_dev_class);
		pr_err("Class creation for gaming keyboard static backlight failed (likely a name collision with another Acer driver, e.g. linuwu-sense): %d\n",
		       err);
		gkbbl_static_dev_class = NULL;
		unregister_chrdev_region(gkbbl_static_dev, 1);
		return err;
	}

	gkbbl_static_dev_class->dev_uevent = gkbbl_static_dev_uevent;

	cdev_init(&gkbbl_static_dev_data.cdev, &gkbbl_static_dev_fops);
	gkbbl_static_dev_data.cdev.owner = THIS_MODULE;

	err = cdev_add(&gkbbl_static_dev_data.cdev, gkbbl_static_dev, 1);
	if (err < 0) {
		pr_err("cdev_add for gaming keyboard static backlight failed: %d\n", err);
		class_destroy(gkbbl_static_dev_class);
		gkbbl_static_dev_class = NULL;
		unregister_chrdev_region(gkbbl_static_dev, 1);
		return err;
	}

	if (IS_ERR(device_create(gkbbl_static_dev_class, NULL, gkbbl_static_dev, NULL, "%s-%d",
				  GAMING_KBBL_STATIC_CHR,
				  GAMING_KBBL_STATIC_MINOR))) {
		pr_err("device_create for gaming keyboard static backlight failed\n");
		cdev_del(&gkbbl_static_dev_data.cdev);
		class_destroy(gkbbl_static_dev_class);
		gkbbl_static_dev_class = NULL;
		unregister_chrdev_region(gkbbl_static_dev, 1);
		return -ENODEV;
	}

	return 0;
}

static int __init gaming_kbbl_poll_and_enable_zones(void)
{
	u64 gaming_sysinfo;
	/*
	 * Querying GetGamingSysInfo appears to be required to enable Nitro AN515-57
	 * and possibly other Acer (Predator/Nitro) 4 zone LED keyboards.
	 */
	WMI_gaming_execute_u64(ACER_WMID_GET_GAMING_SYS_INFO_METHODID, 0, &gaming_sysinfo);
	/* Turn on all 4 zones */
	WMI_gaming_execute_u64(ACER_WMID_SET_GAMING_LED_METHODID, 8L | (15UL<<40), NULL);
	return 0;
}

/* As gaming_kbbl_cdev_exit, for the static node. */
static void gaming_kbbl_static_cdev_exit(void)
{
	if (!gkbbl_static_dev_class)
		return;

	device_destroy(gkbbl_static_dev_class, gkbbl_static_dev);

	class_unregister(gkbbl_static_dev_class);
	class_destroy(gkbbl_static_dev_class);
	gkbbl_static_dev_class = NULL;
	cdev_del(&gkbbl_static_dev_data.cdev);

	unregister_chrdev_region(gkbbl_static_dev, 1);
}

/*
 * Removes the three gaming lighting nodes, whichever exist. For unload and
 * for every failure path of module init after they were created: a node
 * left behind would point into the freed module.
 */
static void gaming_cdevs_exit(void)
{
	gaming_kbbl_cdev_exit();
	gaming_kbbl_static_cdev_exit();
	lightbar_cdev_exit();
}

/*
 * Backlight device
 */
static struct backlight_device *acer_backlight_device;

static int read_brightness(struct backlight_device *bd)
{
	u32 value;
	get_u32(&value, ACER_CAP_BRIGHTNESS);
	return value;
}

static int update_bl_status(struct backlight_device *bd)
{
	int intensity = backlight_get_brightness(bd);

	set_u32(intensity, ACER_CAP_BRIGHTNESS);

	return 0;
}

static const struct backlight_ops acer_bl_ops = {
	.get_brightness = read_brightness,
	.update_status = update_bl_status,
};

static int acer_backlight_init(struct device *dev)
{
	struct backlight_properties props;
	struct backlight_device *bd;

	memset(&props, 0, sizeof(struct backlight_properties));
	props.type = BACKLIGHT_PLATFORM;
	props.max_brightness = max_brightness;
	bd = backlight_device_register("acer-wmi", dev, NULL, &acer_bl_ops,
				       &props);
	if (IS_ERR(bd)) {
		pr_err("Could not register Acer backlight device\n");
		acer_backlight_device = NULL;
		return PTR_ERR(bd);
	}

	acer_backlight_device = bd;

	bd->props.power = FB_BLANK_UNBLANK;
	bd->props.brightness = read_brightness(bd);
	backlight_update_status(bd);
	return 0;
}

static void acer_backlight_exit(void)
{
	backlight_device_unregister(acer_backlight_device);
}

/*
 * Accelerometer device
 */
static acpi_handle gsensor_handle;

static int acer_gsensor_init(void)
{
	acpi_status status;
	struct acpi_buffer output;
	union acpi_object out_obj;

	output.length = sizeof(out_obj);
	output.pointer = &out_obj;
	status = acpi_evaluate_object(gsensor_handle, "_INI", NULL, &output);
	if (ACPI_FAILURE(status))
		return -1;

	return 0;
}

static int acer_gsensor_open(struct input_dev *input)
{
	return acer_gsensor_init();
}

static int acer_gsensor_event(void)
{
	acpi_status status;
	struct acpi_buffer output;
	union acpi_object out_obj[5];

	if (!acer_wmi_accel_dev)
		return -1;

	output.length = sizeof(out_obj);
	output.pointer = out_obj;

	status = acpi_evaluate_object(gsensor_handle, "RDVL", NULL, &output);
	if (ACPI_FAILURE(status))
		return -1;

	if (out_obj->package.count != 4)
		return -1;

	input_report_abs(acer_wmi_accel_dev, ABS_X,
		(s16)out_obj->package.elements[0].integer.value);
	input_report_abs(acer_wmi_accel_dev, ABS_Y,
		(s16)out_obj->package.elements[1].integer.value);
	input_report_abs(acer_wmi_accel_dev, ABS_Z,
		(s16)out_obj->package.elements[2].integer.value);
	input_sync(acer_wmi_accel_dev);
	return 0;
}

static int acer_get_fan_speed(int fan)
{
	if (has_cap(ACER_CAP_FAN_SPEED_READ)) {
		acpi_status status;
		u64 fanspeed;

		status = WMI_gaming_execute_u64(
			ACER_WMID_GET_GAMING_SYS_INFO_METHODID,
			fan == 0 ? ACER_WMID_CMD_GET_PREDATOR_V4_CPU_FAN_SPEED :
				   ACER_WMID_CMD_GET_PREDATOR_V4_GPU_FAN_SPEED,
			&fanspeed);

		if (ACPI_FAILURE(status))
			return -EIO;

		return FIELD_GET(ACER_PREDATOR_V4_FAN_SPEED_READ_BIT_MASK, fanspeed);
	}
	return -EOPNOTSUPP;
}

/*
 *  Predator series turbo button
 */

/*
 * sysfs attribute exposing turbo_state to userspace. The physical
 * Predator/Turbo key toggles this entirely inside the kernel via WMI
 * (fan mode, overclock, LED) with no input event reported and no change to
 * the standard cpufreq governor/EPP files, so userspace previously had no
 * way at all to know the key had been pressed. Best-effort: if creating it
 * fails, the driver still loads and works exactly as before, just without
 * this one extra attribute.
 */
static ssize_t turbo_state_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	return sysfs_emit(buf, "%d\n", turbo_state);
}

/*
 * Writing 0 leaves Turbo and writing 1 enters it, for Predator Sense switching
 * modes. Only the key used to change turbo_state, so Turbo picked in the app
 * left the Turbo LED dark, and Turbo entered with the key and left in the app
 * kept the flag at 1, so the next key press switched Turbo off.
 *
 * Writing 1 lights the LED and sets the flag, nothing else. It is what the
 * official app does when Turbo is picked there (SetGamingLEDBehavior 0x10001
 * in OverclockPage_OCButton). The fan is not touched, because userspace has
 * already applied the fan plan of the mode it switches to, and a WMI fan write
 * here would undo it behind its back. Neither is the overclock: the official
 * app never raises it on that switch either, the CPU/GPU overclock levels
 * (misc settings 7 and 5) being the user's own choice on its overclock page.
 * Its extra misc setting 1 write is left out too: what it does is unknown,
 * and the key, which lights the same LED, never sends it.
 *
 * Refused with -EOPNOTSUPP on a model without the Turbo LED, so other models
 * behave as before.
 *
 * Writing 0 puts the LED and the overclock back as the key's "off" branch
 * does, the fan again excepted. A write that matches the current state changes
 * nothing, so the key keeps toggling from the state it finds.
 */
static ssize_t turbo_state_store(struct device *dev, struct device_attribute *attr,
				 const char *buf, size_t count)
{
	u8 value;

	if (kstrtou8(buf, 0, &value) || value > 1)
		return -EINVAL;
	/* No Turbo LED here: nothing to light, and the flag is left alone. */
	if (value && !has_cap(ACER_CAP_TURBO_LED))
		return -EOPNOTSUPP;

	mutex_lock(&turbo_lock);
	if (value && !turbo_state) {
		turbo_state = 1;
		/* Turn on turbo led */
		WMID_gaming_set_u64(0x10001, ACER_CAP_TURBO_LED);
	} else if (!value && turbo_state) {
		turbo_state = 0;
		/* Turn off turbo led */
		WMID_gaming_set_u64(0x1, ACER_CAP_TURBO_LED);

		/* Set OC to normal */
		WMID_gaming_set_u64(0x5, ACER_CAP_TURBO_OC);
		WMID_gaming_set_u64(0x7, ACER_CAP_TURBO_OC);
	}
	mutex_unlock(&turbo_lock);

	return count;
}
static DEVICE_ATTR_RW(turbo_state);

/*
 * Keyboard backlight auto-off timer (turns the keyboard backlight off after
 * ~30s of no key presses). Uses the same WMID_GUID3 WMI interface as the
 * wireless/bluetooth device-status calls above, but as a plain u64 in/out
 * method (function 1 = set, function 2 = get) instead of the wmid3_gds_*
 * struct format those use - this encoding is confirmed working on real
 * hardware by the out-of-tree Linuwu-Sense driver, a sibling fork of this
 * one. Read/write and best-effort like turbo_state above: on a model where
 * this WMI method isn't implemented, show/store just return an error and
 * nothing else in the driver is affected.
 */
#define ACER_WMID_SET_FUNCTION		1
#define ACER_WMID_GET_FUNCTION		2
#define ACER_BACKLIGHT_TIMEOUT_GET_ARG		0x88401ULL
#define ACER_BACKLIGHT_TIMEOUT_ON		0x1E0000088402ULL
#define ACER_BACKLIGHT_TIMEOUT_OFF		0x88402ULL
#define ACER_BACKLIGHT_TIMEOUT_SHIFT		40
#define ACER_BACKLIGHT_TIMEOUT_SECONDS		0x1E
#define ACER_BACKLIGHT_BRIGHTNESS_SHIFT		32

static acpi_status WMI_function_execute_u64(u32 method_id, u64 in, u64 *out)
{
	struct acpi_buffer input = { (acpi_size) sizeof(u64), (void *)(&in) };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	u64 tmp = 0;
	acpi_status status;

	status = wmi_evaluate_method(WMID_GUID3, 0, method_id, &input, &result);
	if (ACPI_FAILURE(status))
		return status;

	obj = (union acpi_object *) result.pointer;
	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER) {
			if (obj->buffer.length == sizeof(u32))
				tmp = *((u32 *) obj->buffer.pointer);
			else if (obj->buffer.length == sizeof(u64))
				tmp = *((u64 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			tmp = (u64) obj->integer.value;
		}
	}
	if (out)
		*out = tmp;
	kfree(result.pointer);
	return status;
}

static ssize_t backlight_timeout_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	acpi_status status;
	u64 result;

	status = WMI_function_execute_u64(ACER_WMID_GET_FUNCTION,
					   ACER_BACKLIGHT_TIMEOUT_GET_ARG, &result);
	if (ACPI_FAILURE(status))
		return -ENODEV;

	/*
	 * Decoded the way the Windows app does it: byte 0 is the status, byte 4
	 * is the brightness the firmware reports, byte 5 is the timeout in
	 * seconds (30 = auto-off on, 0 = off). Comparing the whole u64 against
	 * a fixed pattern returned -ENODATA whenever the brightness byte was
	 * not zero.
	 */
	if (result & 0xFF)
		return -ENODATA;
	switch ((result >> ACER_BACKLIGHT_TIMEOUT_SHIFT) & 0xFF) {
	case ACER_BACKLIGHT_TIMEOUT_SECONDS:
		return sysfs_emit(buf, "1\n");
	case 0:
		return sysfs_emit(buf, "0\n");
	default:
		return -ENODATA;
	}
}

static ssize_t backlight_timeout_store(struct device *dev, struct device_attribute *attr,
					const char *buf, size_t count)
{
	acpi_status status;
	u64 result;
	u64 arg;
	bool enable;

	if (kstrtobool(buf, &enable))
		return -EINVAL;

	arg = enable ? ACER_BACKLIGHT_TIMEOUT_ON : ACER_BACKLIGHT_TIMEOUT_OFF;

	/*
	 * Carry the brightness the firmware reports instead of always writing
	 * 0, like the Windows app's read-modify-write. If the read fails the
	 * original constant is used unchanged.
	 */
	status = WMI_function_execute_u64(ACER_WMID_GET_FUNCTION,
					   ACER_BACKLIGHT_TIMEOUT_GET_ARG, &result);
	if (ACPI_SUCCESS(status) && !(result & 0xFF))
		arg |= ((result >> ACER_BACKLIGHT_BRIGHTNESS_SHIFT) & 0xFFULL)
			<< ACER_BACKLIGHT_BRIGHTNESS_SHIFT;

	status = WMI_function_execute_u64(ACER_WMID_SET_FUNCTION, arg, &result);
	if (ACPI_FAILURE(status))
		return -ENODEV;

	return count;
}
static DEVICE_ATTR_RW(backlight_timeout);

/*
 * CoolBoost through the same WMID_GUID3 u64 Set/Get Function methods the
 * Windows app uses (issues #97/#103), instead of a raw EC byte whose offset
 * differs between EC generations. Encoding from the official app: Set takes
 * 0x7 with the on/off flag at bit 16; Get takes 0x207. In both answers byte 0
 * is the status (0 = success) and, for Get, byte 1 is the state (1 = on).
 *
 * Created at bind only when the Get call answers with status 0, like
 * discrete_gpu_mode: the firmware decides, not a model list. The probe only
 * reads, it never writes.
 */
#define ACER_COOLBOOST_GET_ARG		0x207ULL
#define ACER_COOLBOOST_SET_ARG		0x7ULL
#define ACER_COOLBOOST_SET_SHIFT	16

static int acer_coolboost_get(bool *enabled)
{
	acpi_status status;
	u64 result;

	status = WMI_function_execute_u64(ACER_WMID_GET_FUNCTION,
					   ACER_COOLBOOST_GET_ARG, &result);
	if (ACPI_FAILURE(status))
		return -ENODEV;
	if (result & 0xFF)
		return -EOPNOTSUPP;

	*enabled = ((result >> 8) & 0xFF) == 1;
	return 0;
}

static ssize_t coolboost_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	bool enabled;
	int err;

	err = acer_coolboost_get(&enabled);
	if (err)
		return err;

	return sysfs_emit(buf, "%d\n", enabled);
}

static ssize_t coolboost_store(struct device *dev, struct device_attribute *attr,
			       const char *buf, size_t count)
{
	acpi_status status;
	u64 result;
	u8 value;

	if (kstrtou8(buf, 0, &value) || value > 1)
		return -EINVAL;

	status = WMI_function_execute_u64(ACER_WMID_SET_FUNCTION,
					   ACER_COOLBOOST_SET_ARG |
					   ((u64)value << ACER_COOLBOOST_SET_SHIFT),
					   &result);
	if (ACPI_FAILURE(status))
		return -ENODEV;
	if (result & 0xFF)
		return -EIO;

	return count;
}
static DEVICE_ATTR_RW(coolboost);

/*
 * Raw thermal-profile access.
 *
 * platform_profile only exposes the subset of modes this driver knows how to
 * name, and the mapping it uses (BALANCED=0, QUIET=1, PERFORMANCE=2, TURBO=3,
 * ECO=4) does not hold on every firmware. Measured on a Predator PHN16-73
 * (Arrow Lake, BIOS V1.26), writing each index and reading the package power
 * limit back from intel-rapl-mmio:
 *
 *	index 6 ->  45 W PL1 /  50 W PL2
 *	index 0 ->  55 W PL1 / 160 W PL2
 *	index 1 ->  70 W PL1 / 160 W PL2
 *	index 4 ->  95 W PL1 / 160 W PL2
 *	index 5 -> 115 W PL1 / 160 W PL2
 *
 * A clean five-step ladder, matching the five modes the model's manual lists
 * (Eco, Quiet, Balanced, Performance, Turbo). The supported-profiles bitmask
 * for that machine is 0x73 - bits 0, 1, 4, 5, 6 - i.e. exactly the indices the
 * firmware accepts: bit N means index N. Indices 2, 3 and 7 are rejected with a
 * non-zero status and change nothing.
 *
 * Under the enum above, that firmware's strongest mode (index 5, 115 W) and its
 * weakest (index 6) have no name at all, so platform_profile cannot reach
 * either, and the three it does expose end up labelled in the wrong order.
 *
 * Rather than hard-code a second mapping - which would only move the problem to
 * the next firmware - these attributes hand the raw index and the raw bitmask to
 * userspace, which can probe each supported index and rank them by the power
 * limit it observes. platform_profile keeps working exactly as before.
 *
 * Best-effort like turbo_state: on hardware without this WMI method both
 * attributes just return an error.
 */
/*
 * Wake anything poll()ing the thermal_profile attribute.
 *
 * The index moves from three places: this driver's own sysfs store, the mode
 * key handled entirely in acer_thermal_profile_change() below, and the
 * platform_profile core. Userspace has no way to learn about the last two
 * except by asking again, so Predator Sense polled every five seconds and a
 * mode could be displayed for that long before its CPU settings were applied -
 * or skipped altogether if the key was pressed twice inside one interval.
 *
 * sysfs_notify() lets it wait on the file instead, so a key press is acted on
 * as it happens and the poll becomes a backstop rather than the mechanism.
 */
static void acer_thermal_profile_notify(void);

static ssize_t thermal_profile_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	u8 value;
	int err;

	err = WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_PLATFORM_PROFILE, &value);
	if (err)
		return err;

	return sysfs_emit(buf, "%u\n", value);
}

static ssize_t thermal_profile_store(struct device *dev, struct device_attribute *attr,
				     const char *buf, size_t count)
{
	u8 supported;
	u8 value;
	int err;

	if (kstrtou8(buf, 0, &value))
		return -EINVAL;

	/*
	 * The firmware is the authority and validates the index itself, without
	 * side effects on a refusal - but it reports that refusal the same way
	 * it reports a broken WMI call, so both would reach userspace as -EIO
	 * and an unsupported index would look like a hardware fault.
	 *
	 * Checking the advertised bitmask first separates the two: -EINVAL for
	 * an index this machine does not have, -EIO only when the interface
	 * itself failed. The check is skipped when the bitmask cannot be read,
	 * so a firmware that under-reports its own set never becomes
	 * unreachable through this attribute.
	 */
	if (!WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES, &supported) &&
	    (value >= BITS_PER_BYTE || !(supported & BIT(value))))
		return -EINVAL;

	err = WMID_gaming_set_misc_setting(ACER_WMID_MISC_SETTING_PLATFORM_PROFILE, value);
	if (err)
		return err;

	acer_thermal_profile_notify();

	return count;
}
static DEVICE_ATTR_RW(thermal_profile);

static ssize_t thermal_profile_supported_show(struct device *dev, struct device_attribute *attr,
					      char *buf)
{
	u8 value;
	int err;

	err = WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES, &value);
	if (err)
		return err;

	/* Bitmask: bit N set means index N is a valid thermal_profile value. */
	return sysfs_emit(buf, "0x%02x\n", value);
}
static DEVICE_ATTR_RO(thermal_profile_supported);

/*
 * fan_behavior (read only, 0444): what the firmware reports for each fan
 * group through WMI method 15, the read side of the Auto/Max call the
 * official app uses. Created only for quirks with wmi_fan_behavior_read, and
 * it never writes: no method 14 call here, at probe or anywhere else.
 *
 * One line, one "group=value" pair per fan group the quirk declares:
 *   cpu=auto gpu=max
 * value is auto, max or custom; raw:0x... when the firmware answers with a
 * mode outside those three (the whole 64-bit result, so nothing is lost);
 * error:<errno> when the call itself failed for that group.
 */
static int fan_behavior_emit(char *buf, int len, const char *group, u16 fan_bitmap)
{
	enum acer_wmi_gaming_fan_mode mode;
	u64 raw;
	int err;

	err = WMID_gaming_get_fan_behavior(fan_bitmap, &mode);
	if (!err) {
		const char *name;

		switch (mode) {
		case ACER_WMID_FAN_MODE_AUTO:
			name = "auto";
			break;
		case ACER_WMID_FAN_MODE_TURBO:
			name = "max";
			break;
		default:
			name = "custom";
			break;
		}
		return sysfs_emit_at(buf, len, "%s%s=%s", len ? " " : "", group, name);
	}

	if (err == -ENXIO && !WMID_gaming_get_fan_behavior_raw(fan_bitmap, &raw))
		return sysfs_emit_at(buf, len, "%s%s=raw:0x%llx", len ? " " : "", group, raw);

	return sysfs_emit_at(buf, len, "%s%s=error:%d", len ? " " : "", group, err);
}

static ssize_t fan_behavior_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	int len = 0;

	if (quirks->cpu_fans)
		len += fan_behavior_emit(buf, len, "cpu", ACER_GAMING_FAN_BEHAVIOR_CPU);
	if (quirks->gpu_fans)
		len += fan_behavior_emit(buf, len, "gpu", ACER_GAMING_FAN_BEHAVIOR_GPU);

	len += sysfs_emit_at(buf, len, "\n");

	return len;
}
static DEVICE_ATTR_RO(fan_behavior);

/*
 * PHN16-72 rear cover logo.
 *
 * The logo uses dedicated colour methods 12/13 and the enable gate
 * in method 20, target 2. Unlike the generic WMI light bar, it does
 * not take its RGB colour from the method-20 frame.
 *
 * Protocol reference: Div-Linuwu-Sense PR #20, adapted from Nekro-Sense.
 * Independently verified on PHN16-72 / EQE_RTX hardware.
 *
 * Sysfs format: RRGGBB,brightness,enabled
 */
static int cover_logo_read(u8 reply[6])
{
	u8 selector[8] = { 1 };
	int err;

	mutex_lock(&lightbar_lock);
	lightbar_pace();
	err = lightbar_wmi(ACER_WMID_GET_COVER_LOGO_METHODID,
			   selector, sizeof(selector), reply, 6);
	lightbar_paced();
	mutex_unlock(&lightbar_lock);

	if (err)
		return err;

	if (reply[4] > 100)
		return -EIO;

	return 0;
}

static ssize_t cover_logo_show(struct device *dev,
			       struct device_attribute *attr, char *buf)
{
	u8 reply[6];
	int err;

	err = cover_logo_read(reply);
	if (err)
		return err;

	/*
	 * The firmware returns flags rather than a strict Boolean.
	 * Hardware readback has shown both 0x01 and 0x03 when enabled.
	 */
	return sysfs_emit(buf, "%02x%02x%02x,%u,%u\n",
			  reply[1], reply[2], reply[3], reply[4],
			  !!(reply[5] & BIT(0)));
}

static ssize_t cover_logo_store(struct device *dev,
				struct device_attribute *attr,
				const char *buf, size_t count)
{
	char input[16];
	char *cursor, *rgb, *brightness_value, *enabled_value;
	u32 colour, result = 0;
	u8 brightness, enabled;
	u8 colour_input[6] = { 1 };
	u8 gate_input[16] = { [9] = 2 };
	acpi_status status;
	int err = 0;

	if (!count || count >= sizeof(input) || memchr(buf, '\0', count))
		return -EINVAL;

	memcpy(input, buf, count);
	input[count] = '\0';

	if (input[count - 1] == '\n')
		input[count - 1] = '\0';

	cursor = input;
	rgb = strsep(&cursor, ",");
	brightness_value = strsep(&cursor, ",");
	enabled_value = strsep(&cursor, ",");

	if (!rgb || !brightness_value || !enabled_value || cursor)
		return -EINVAL;

	if (strlen(rgb) != 6 ||
	    strspn(rgb, "0123456789abcdefABCDEF") != 6 ||
	    kstrtou32(rgb, 16, &colour))
		return -EINVAL;

	if (!*brightness_value ||
	    strspn(brightness_value, "0123456789") != strlen(brightness_value) ||
	    kstrtou8(brightness_value, 10, &brightness) ||
	    brightness > 100)
		return -EINVAL;

	if (strlen(enabled_value) != 1 ||
	    (enabled_value[0] != '0' && enabled_value[0] != '1'))
		return -EINVAL;

	enabled = enabled_value[0] - '0';

	if (!enabled)
		brightness = 0;

	colour_input[1] = (colour >> 16) & 0xff;
	colour_input[2] = (colour >> 8) & 0xff;
	colour_input[3] = colour & 0xff;
	colour_input[4] = brightness;
	colour_input[5] = enabled;
	gate_input[0] = enabled;

	/*
	 * Keep the two WMI calls together under the same lock used by
	 * the existing keyboard and light-bar writers.
	 */
	mutex_lock(&lightbar_lock);

	lightbar_read_valid = false;
	lightbar_pace();

	status = WMI_gaming_execute_u8_array(
		ACER_WMID_SET_COVER_LOGO_METHODID,
		colour_input, sizeof(colour_input), &result);

	if (ACPI_FAILURE(status) || (result & 0xff)) {
		err = -EIO;
		goto out_unlock;
	}

	status = WMI_gaming_execute_u8_array(
		ACER_WMID_SET_GAMINGKBBL_METHODID,
		gate_input, sizeof(gate_input), &result);

	if (ACPI_FAILURE(status) || (result & 0xff))
		err = -EIO;

out_unlock:
	lightbar_paced();
	mutex_unlock(&lightbar_lock);

	return err ? err : count;
}

static DEVICE_ATTR_RW(cover_logo);

/*
 * GPU mux switch (hybrid vs discrete-only), the same misc-setting index the
 * Windows app uses (Set_System_GPUMode / Get_GPUMode_Support, index 2): 1 is
 * hybrid, 2 is discrete only. The attribute is only created when the
 * firmware answers the read with one of those two values, so machines
 * without a mux never get it. The firmware takes the request now but the GPU
 * routing only changes on the next boot, same as on Windows.
 *
 * UNCONFIRMED on real hardware: written from decompiled Windows source.
 */
#define ACER_GPU_MODE_HYBRID		1
#define ACER_GPU_MODE_DISCRETE		2

static ssize_t discrete_gpu_mode_show(struct device *dev, struct device_attribute *attr, char *buf)
{
	u8 value;
	int err;

	err = WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_GPU_MODE, &value);
	if (err)
		return err;
	if (value != ACER_GPU_MODE_HYBRID && value != ACER_GPU_MODE_DISCRETE)
		return -ENODATA;

	return sysfs_emit(buf, "%u\n", value);
}

static ssize_t discrete_gpu_mode_store(struct device *dev, struct device_attribute *attr,
				       const char *buf, size_t count)
{
	u8 value;
	int err;

	err = kstrtou8(buf, 0, &value);
	if (err)
		return err;
	if (value != ACER_GPU_MODE_HYBRID && value != ACER_GPU_MODE_DISCRETE)
		return -EINVAL;

	err = WMID_gaming_set_misc_setting(ACER_WMID_MISC_SETTING_GPU_MODE, value);
	if (err)
		return err;

	return count;
}
static DEVICE_ATTR_RW(discrete_gpu_mode);

static void acer_toggle_turbo(void)
{
	mutex_lock(&turbo_lock);
	if (turbo_state) {
		turbo_state = 0;
		/* Turn off turbo led */
		WMID_gaming_set_u64(0x1, ACER_CAP_TURBO_LED);

		/* Set FAN mode to auto */
		WMID_gaming_set_fan_mode(0x1);

		/* Set OC to normal */
		WMID_gaming_set_u64(0x5, ACER_CAP_TURBO_OC);
		WMID_gaming_set_u64(0x7, ACER_CAP_TURBO_OC);
	} else {
		turbo_state = 1;
		/* Turn on turbo led */
		WMID_gaming_set_u64(0x10001, ACER_CAP_TURBO_LED);

		/* Set FAN mode to turbo */
		WMID_gaming_set_fan_mode(0x2);

		/* Set OC to turbo mode */
		WMID_gaming_set_u64(0x205, ACER_CAP_TURBO_OC);
		WMID_gaming_set_u64(0x207, ACER_CAP_TURBO_OC);
	}
	mutex_unlock(&turbo_lock);
}

/*
 * Seed turbo_state from the firmware instead of assuming "off". The Windows
 * app reads the LED state back (GetGamingLED, input 1) and treats
 * (r >> 8) & 3 == 1 as turbo on, the value being written at bit 16 shifted
 * down by 8. Without this the state was stale after boot or resume and the
 * first key press could toggle the wrong way. Read-only and best-effort: if
 * the call fails, the current value is left alone.
 */
static void acer_sync_turbo_state(void)
{
	u64 value;

	if (!has_cap(ACER_CAP_TURBO_LED))
		return;
	mutex_lock(&turbo_lock);
	if (ACPI_SUCCESS(WMID_gaming_get_u64(&value, ACER_CAP_TURBO_LED)) &&
	    !(value & 0xFF))
		turbo_state = ((value >> 8) & 0x3) == 1;
	mutex_unlock(&turbo_lock);
}

#if RTLNX_VER_MIN(6, 14, 0)
static int
acer_predator_v4_platform_profile_get(struct device *dev,
				    	enum platform_profile_option *profile)
#else
static int
acer_predator_v4_platform_profile_get(struct platform_profile_handler *pprof,
						enum platform_profile_option *profile)
#endif
{
	u8 tp;
	int err;

#if RTLNX_VER_MIN(6, 14, 0)
	err = WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_PLATFORM_PROFILE, &tp);
	if (err)
		return err;
#else
	err = ec_read(ACER_PREDATOR_V4_THERMAL_PROFILE_EC_OFFSET, &tp);

	if (err < 0)
		return err;
#endif

	switch (tp) {
	case ACER_PP_TURBO:
		*profile = PLATFORM_PROFILE_PERFORMANCE;
		break;
	case ACER_PP_PERFORMANCE:
		*profile = PLATFORM_PROFILE_BALANCED_PERFORMANCE;
		break;
	case ACER_PP_BALANCED:
		*profile = PLATFORM_PROFILE_BALANCED;
		break;
	case ACER_PP_QUIET:
		*profile = PLATFORM_PROFILE_QUIET;
		break;
	case ACER_PP_ECO:
		*profile = PLATFORM_PROFILE_LOW_POWER;
		break;
	default:
		return -EOPNOTSUPP;
	}

	return 0;
}

#if RTLNX_VER_MIN(6, 14, 0)
static int
acer_predator_v4_platform_profile_set(struct device *dev,
				      enum platform_profile_option profile)
#else
static int
acer_predator_v4_platform_profile_set(struct platform_profile_handler *pprof,
				      enum platform_profile_option profile)
#endif
{
	int err ,tp;

	switch (profile) {
	case PLATFORM_PROFILE_PERFORMANCE:
		tp = ACER_PP_TURBO;
		break;
	case PLATFORM_PROFILE_BALANCED_PERFORMANCE:
		tp = ACER_PP_PERFORMANCE;
		break;
	case PLATFORM_PROFILE_BALANCED:
		tp = ACER_PP_BALANCED;
		break;
	case PLATFORM_PROFILE_QUIET:
		tp = ACER_PP_QUIET;
		break;
	case PLATFORM_PROFILE_LOW_POWER:
		tp = ACER_PP_ECO;
		break;
	default:
		return -EOPNOTSUPP;
	}

	#if RTLNX_VER_MIN(6, 14, 0)
	err = WMID_gaming_set_misc_setting(ACER_WMID_MISC_SETTING_PLATFORM_PROFILE, tp);
	if (err)
		return err;
	#else
	acpi_status status;
	status = WMI_gaming_execute_u64(
		ACER_WMID_SET_GAMING_MISC_SETTING_METHODID, tp, NULL);

	if (ACPI_FAILURE(status))
		return -EIO;
	#endif

	if (tp != acer_predator_v4_max_perf) {
		#if RTLNX_VER_MIN(6, 14, 0)
		/* The mode key sends this back as a WMI command value. */
		last_non_turbo_profile = (tp << 8) |
			ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET_WMI;
		#else
		last_non_turbo_profile = tp;
		#endif
	}

	return 0;
}

/*
 * On some systems the platform_profile class isn't fully initialized yet
 * when facer probes (boot-order race, more common on newer kernels), so
 * registration can fail transiently even though nothing is actually wrong
 * with the hardware. Retry a few times before giving up.
 */
#define ACER_PLATFORM_PROFILE_MAX_RETRIES 10
#define ACER_PLATFORM_PROFILE_RETRY_DELAY_MS 100

#if RTLNX_VER_MIN(6, 14, 0)
static int
acer_predator_v4_platform_profile_probe(void *drvdata, unsigned long *choices)
{
	unsigned long supported_profiles;
	int err;

	err = WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES,
					   (u8 *)&supported_profiles);
	if (err)
		return err;

	/* Iterate through supported profiles in order of increasing performance */
	if (test_bit(ACER_PP_ECO, &supported_profiles)) {
		set_bit(PLATFORM_PROFILE_LOW_POWER, choices);
		acer_predator_v4_max_perf = ACER_PP_ECO;
		last_non_turbo_profile = ACER_PP_ECO;
	}

	if (test_bit(ACER_PP_QUIET, &supported_profiles)) {
		set_bit(PLATFORM_PROFILE_QUIET, choices);
		acer_predator_v4_max_perf = ACER_PP_QUIET;
		last_non_turbo_profile = ACER_PP_QUIET;
	}

	if (test_bit(ACER_PP_BALANCED, &supported_profiles)) {
		set_bit(PLATFORM_PROFILE_BALANCED, choices);
		acer_predator_v4_max_perf = ACER_PP_BALANCED;
		last_non_turbo_profile = ACER_PP_BALANCED;
	}

	if (test_bit(ACER_PP_PERFORMANCE, &supported_profiles)) {
		set_bit(PLATFORM_PROFILE_BALANCED_PERFORMANCE, choices);
		acer_predator_v4_max_perf = ACER_PP_PERFORMANCE;

		/* We only use this profile as a fallback option in case no prior
		 * profile is supported.
		 */
		if (last_non_turbo_profile < 0)
			last_non_turbo_profile = ACER_PP_PERFORMANCE;
	}

	if (test_bit(ACER_PP_TURBO, &supported_profiles)) {
		set_bit(PLATFORM_PROFILE_PERFORMANCE, choices);
		acer_predator_v4_max_perf = ACER_PP_TURBO;

		/* We need to handle the hypothetical case where only the turbo profile
		 * is supported. In this case the turbo toggle will essentially be a
		 * no-op.
		 */
		if (last_non_turbo_profile < 0)
			last_non_turbo_profile = ACER_PP_TURBO;
	}

	return 0;
}

static const struct platform_profile_ops acer_predator_v4_platform_profile_ops = {
	.probe = acer_predator_v4_platform_profile_probe,
	.profile_get = acer_predator_v4_platform_profile_get,
	.profile_set = acer_predator_v4_platform_profile_set,
};

static int acer_platform_profile_setup(struct platform_device *device)
{
	if (quirks->predator_v4) {
		int retry;

		for (retry = 0; retry < ACER_PLATFORM_PROFILE_MAX_RETRIES; retry++) {
			platform_profile_device = devm_platform_profile_register(
				&device->dev, "acer-wmi", NULL, &acer_predator_v4_platform_profile_ops);
			if (!IS_ERR(platform_profile_device))
				break;
			msleep(ACER_PLATFORM_PROFILE_RETRY_DELAY_MS);
		}
		if (IS_ERR(platform_profile_device)) {
			pr_warn("platform profile registration failed after %d retries\n",
				ACER_PLATFORM_PROFILE_MAX_RETRIES);
			return PTR_ERR(platform_profile_device);
		}
		if (retry > 0)
			pr_info("platform profile registered on attempt %d\n", retry + 1);

		platform_profile_support = true;

		/* Set default non-turbo profile  */
		last_non_turbo_profile =
			ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
	}
	return 0;
}

/* devm_platform_profile_register() ties cleanup to the device, nothing to do here. */
static void acer_platform_profile_teardown(void)
{
}

#else
static int acer_platform_profile_setup(void)
{
	if (quirks->predator_v4) {
		int err;
		int retry;

		platform_profile_handler.profile_get =
			acer_predator_v4_platform_profile_get;
		platform_profile_handler.profile_set =
			acer_predator_v4_platform_profile_set;

		set_bit(PLATFORM_PROFILE_PERFORMANCE,
			platform_profile_handler.choices);
		set_bit(PLATFORM_PROFILE_BALANCED_PERFORMANCE,
			platform_profile_handler.choices);
		set_bit(PLATFORM_PROFILE_BALANCED,
			platform_profile_handler.choices);
		set_bit(PLATFORM_PROFILE_QUIET,
			platform_profile_handler.choices);
		set_bit(PLATFORM_PROFILE_LOW_POWER,
			platform_profile_handler.choices);

		for (retry = 0; retry < ACER_PLATFORM_PROFILE_MAX_RETRIES; retry++) {
			err = platform_profile_register(&platform_profile_handler);
			if (!err)
				break;
			msleep(ACER_PLATFORM_PROFILE_RETRY_DELAY_MS);
		}
		if (err) {
			pr_warn("platform profile registration failed after %d retries\n",
				ACER_PLATFORM_PROFILE_MAX_RETRIES);
			return err;
		}
		if (retry > 0)
			pr_info("platform profile registered on attempt %d\n", retry + 1);

		platform_profile_support = true;

		/* Set default non-turbo profile  */
		last_non_turbo_profile =
			ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
	}
	return 0;
}

/*
 * Pre-6.14 registers the handler manually (platform_profile_register()), so it
 * has to be unregistered manually too on module removal. Leaving this out
 * makes the kernel's platform_profile class keep the old handler after
 * rmmod/reload, so the next probe on the same boot fails registration with
 * -EEXIST (fan/mode then look "loaded" in --status but have nothing behind
 * them until reboot).
 */
static void acer_platform_profile_teardown(void)
{
	if (platform_profile_support) {
		platform_profile_remove();
		platform_profile_support = false;
	}
}
#endif

/*
 * User-defined mode-key cycles, in WMI profile indices (Quiet 0, Balanced 1,
 * Performance 4, Turbo 5, Eco 6 - see enum
 * acer_predator_v4_thermal_profile_wmi_index).
 *
 * The built-in cycle below is a fixed ladder through every profile the
 * firmware has. That is rarely what anyone wants: Turbo is pointless on
 * battery, Eco is pointless on AC, and which of the middle three matter is a
 * matter of taste. These let userspace say exactly which profiles the key
 * visits and in what order, per power source. Empty (the default) keeps the
 * original behaviour untouched.
 */
#define ACER_MODE_CYCLE_MAX 8

static u8 mode_cycle_ac[ACER_MODE_CYCLE_MAX];
static u8 mode_cycle_ac_len;
static u8 mode_cycle_battery[ACER_MODE_CYCLE_MAX];
static u8 mode_cycle_battery_len;
static DEFINE_MUTEX(mode_cycle_lock);

static ssize_t mode_cycle_format(char *buf, const u8 *cycle, u8 len)
{
	ssize_t written = 0;
	u8 i;

	mutex_lock(&mode_cycle_lock);
	for (i = 0; i < len; i++)
		written += sysfs_emit_at(buf, written, i ? ",%u" : "%u", cycle[i]);
	written += sysfs_emit_at(buf, written, "\n");
	mutex_unlock(&mode_cycle_lock);
	return written;
}

/*
 * Is @value a profile index a cycle is allowed to contain?
 *
 * Two layers, because a cycle entry is not like a thermal_profile write. That
 * one is applied immediately, in front of the person who typed it; a cycle is
 * stored and replayed later from the mode key's WMI notify path, so a bad
 * value is wrong on every key press from then on rather than once.
 *
 * First the static set this driver itself names. These are the only indices
 * acer_mode_cycle_next() can hand to acer_thermal_profile_change(), and
 * anything else would be forwarded to WMI - and through it to firmware SMM -
 * as a number no interface here defines.
 *
 * Then, when the firmware will say, the machine's own supported-profile
 * bitmask. That is the same check thermal_profile_store() makes, and it is
 * skipped the same way when the bitmask cannot be read, so a firmware that
 * under-reports its own set never makes a profile unreachable.
 */
static bool acer_mode_cycle_index_valid(u8 value, u8 supported, bool have_supported)
{
	switch (value) {
	case ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_QUIET:
	case ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_BALANCED:
	case ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_PERFORMANCE:
	case ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_TURBO:
	case ACER_PREDATOR_V4_THERMAL_PROFILE_WMI_ECO:
		break;
	default:
		return false;
	}

	/* Every index above is < BITS_PER_BYTE, so BIT() is in range here. */
	if (have_supported && !(supported & BIT(value)))
		return false;

	return true;
}

static ssize_t mode_cycle_parse(const char *buf, size_t count, u8 *cycle, u8 *len)
{
	u8 parsed[ACER_MODE_CYCLE_MAX];
	u8 parsed_len = 0;
	const char *cursor = buf;
	u8 supported;
	bool have_supported;

	/*
	 * Once for the whole list, not once per entry: each call is a WMI round
	 * trip, and the set cannot change while this write is being parsed.
	 */
	have_supported = !WMID_gaming_get_misc_setting(
		ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES, &supported);

	while (*cursor && cursor < buf + count) {
		unsigned int value;
		int consumed;

		while (*cursor == ',' || *cursor == ' ' || *cursor == '\t' ||
		       *cursor == '\n')
			cursor++;
		if (!*cursor || cursor >= buf + count)
			break;
		if (sscanf(cursor, "%u%n", &value, &consumed) != 1)
			return -EINVAL;
		if (value > U8_MAX)
			return -EINVAL;
		if (!acer_mode_cycle_index_valid((u8)value, supported, have_supported))
			return -EINVAL;
		if (parsed_len >= ACER_MODE_CYCLE_MAX)
			return -E2BIG;
		parsed[parsed_len++] = (u8)value;
		cursor += consumed;
	}

	mutex_lock(&mode_cycle_lock);
	memcpy(cycle, parsed, parsed_len);
	*len = parsed_len;
	mutex_unlock(&mode_cycle_lock);
	return count;
}

static ssize_t mode_cycle_ac_show(struct device *dev,
				  struct device_attribute *attr, char *buf)
{
	return mode_cycle_format(buf, mode_cycle_ac, mode_cycle_ac_len);
}

static ssize_t mode_cycle_ac_store(struct device *dev,
				   struct device_attribute *attr,
				   const char *buf, size_t count)
{
	return mode_cycle_parse(buf, count, mode_cycle_ac, &mode_cycle_ac_len);
}

static ssize_t mode_cycle_battery_show(struct device *dev,
				       struct device_attribute *attr, char *buf)
{
	return mode_cycle_format(buf, mode_cycle_battery,
				 mode_cycle_battery_len);
}

static ssize_t mode_cycle_battery_store(struct device *dev,
					struct device_attribute *attr,
					const char *buf, size_t count)
{
	return mode_cycle_parse(buf, count, mode_cycle_battery,
				&mode_cycle_battery_len);
}

static DEVICE_ATTR_RW(mode_cycle_ac);
static DEVICE_ATTR_RW(mode_cycle_battery);

/*
 * Next profile in the user's cycle, or -1 when no cycle applies.
 *
 * A current profile outside the cycle - the user picked something else in an
 * app - resolves to the first entry rather than being refused, so the key
 * always lands back on a profile the user asked for.
 */
static int acer_mode_cycle_next(bool on_ac)
{
	const u8 *cycle = on_ac ? mode_cycle_ac : mode_cycle_battery;
	u8 len = on_ac ? mode_cycle_ac_len : mode_cycle_battery_len;
	int next = -1;
	u8 current_index;
	u8 i;

	/*
	 * Unlocked fast path: with no cycle configured this must return
	 * before the WMI call below, so an unconfigured machine keeps the
	 * driver's original behaviour with no added firmware traffic. A
	 * concurrent write can only make this read stale, never invalid; the
	 * authoritative length is re-read under the lock.
	 */
	if (!len)
		return -1;
	if (WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_PLATFORM_PROFILE,
					 &current_index))
		return -1;

	mutex_lock(&mode_cycle_lock);
	len = on_ac ? mode_cycle_ac_len : mode_cycle_battery_len;
	if (!len) {
		mutex_unlock(&mode_cycle_lock);
		return -1;
	}
	next = cycle[0];
	for (i = 0; i < len; i++) {
		if (cycle[i] == current_index) {
			next = cycle[(i + 1) % len];
			break;
		}
	}
	mutex_unlock(&mode_cycle_lock);
	return next;
}

static int acer_thermal_profile_change(void)
{
	/*
	 * This mode key can rotate each mode or toggle turbo mode.
	 * On battery, only ECO and BALANCED mode are available.
	 */
	if (quirks->predator_v4) {
		u8 current_tp;
		int tp, err;
		int next_in_cycle;
		u64 on_AC;
		acpi_status status;

		/* Check power source */
		status = WMI_gaming_execute_u64(
			ACER_WMID_GET_GAMING_SYS_INFO_METHODID,
			ACER_WMID_CMD_GET_PREDATOR_V4_BAT_STATUS, &on_AC);

		if (ACPI_FAILURE(status))
			return -EIO;

		/*
		 * A user-defined cycle replaces the fixed ladder below entirely,
		 * including its battery special-case: if someone lists Turbo on
		 * battery that is their call, not the driver's.
		 */
		next_in_cycle = acer_mode_cycle_next(on_AC != 0);
		if (next_in_cycle >= 0) {
			tp = ((u32)next_in_cycle << 8) |
				ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET_WMI;
			goto apply;
		}

		/*
		* Use the same profile readback interface as platform_profile.
		* The legacy EC value may not reflect the active firmware profile
		* on newer Predator models.
		*/
		#if RTLNX_VER_MIN(6, 14, 0)
		err = WMID_gaming_get_misc_setting(
			ACER_WMID_MISC_SETTING_PLATFORM_PROFILE, &current_tp);
		if (err)
			return err;
		#else
		err = ec_read(ACER_PREDATOR_V4_THERMAL_PROFILE_EC_OFFSET,
					&current_tp);
		if (err < 0)
			return err;
		#endif

		switch (current_tp) {
		case ACER_PP_TURBO:
			if (!on_AC)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
			else if (cycle_gaming_thermal_profile)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_ECO_WMI;
			else
				tp = last_non_turbo_profile;
			break;
		case ACER_PP_PERFORMANCE:
			if (!on_AC)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
			else
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI;
			break;
		case ACER_PP_BALANCED:
			if (!on_AC)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_ECO_WMI;
			else if (cycle_gaming_thermal_profile)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_PERFORMANCE_WMI;
			else
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI;
			break;
		case ACER_PP_QUIET:
			if (!on_AC)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
			else if (cycle_gaming_thermal_profile)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
			else
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI;
			break;
		case ACER_PP_ECO:
			if (!on_AC)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_BALANCED_WMI;
			else if (cycle_gaming_thermal_profile)
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_QUIET_WMI;
			else
				tp = ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI;
			break;
		default:
			return -EOPNOTSUPP;
		}

apply:
		status = WMI_gaming_execute_u64(
			ACER_WMID_SET_GAMING_MISC_SETTING_METHODID, tp, NULL);

		if (ACPI_FAILURE(status))
			return -EIO;

		/* Store non-turbo profile for turbo mode toggle*/
		if (tp != ACER_PREDATOR_V4_THERMAL_PROFILE_TURBO_WMI)
			last_non_turbo_profile = tp;

		#if RTLNX_VER_MIN(6, 14, 0)
		platform_profile_notify(platform_profile_device);
		#else
		platform_profile_notify();
		#endif

		acer_thermal_profile_notify();
	}

	return 0;
}

/*
 * Switch series keyboard dock status
 */
static int acer_kbd_dock_state_to_sw_tablet_mode(u8 kbd_dock_state)
{
	switch (kbd_dock_state) {
	case 0x01: /* Docked, traditional clamshell laptop mode */
		return 0;
	case 0x04: /* Stand-alone tablet */
	case 0x40: /* Docked, tent mode, keyboard not usable */
		return 1;
	default:
		pr_warn("Unknown kbd_dock_state 0x%02x\n", kbd_dock_state);
	}

	return 0;
}

static void acer_kbd_dock_get_initial_state(void)
{
	u8 *output, input[8] = { 0x05, 0x00, };
	struct acpi_buffer input_buf = { sizeof(input), input };
	struct acpi_buffer output_buf = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	acpi_status status;
	int sw_tablet_mode;

	status = wmi_evaluate_method(WMID_GUID3, 0, 0x2, &input_buf, &output_buf);
	if (ACPI_FAILURE(status)) {
		pr_err("Error getting keyboard-dock initial status: %s\n",
		       acpi_format_exception(status));
		return;
	}

	obj = output_buf.pointer;
	if (!obj || obj->type != ACPI_TYPE_BUFFER || obj->buffer.length != 8) {
		pr_err("Unexpected output format getting keyboard-dock initial status\n");
		goto out_free_obj;
	}

	output = obj->buffer.pointer;
	if (output[0] != 0x00 || (output[3] != 0x05 && output[3] != 0x45)) {
		pr_err("Unexpected output [0]=0x%02x [3]=0x%02x getting keyboard-dock initial status\n",
		       output[0], output[3]);
		goto out_free_obj;
	}

	sw_tablet_mode = acer_kbd_dock_state_to_sw_tablet_mode(output[4]);
	input_report_switch(acer_wmi_input_dev, SW_TABLET_MODE, sw_tablet_mode);

out_free_obj:
	kfree(obj);
}

static void acer_kbd_dock_event(const struct event_return_value *event)
{
	int sw_tablet_mode;

	if (!has_cap(ACER_CAP_KBD_DOCK))
		return;

	sw_tablet_mode = acer_kbd_dock_state_to_sw_tablet_mode(event->kbd_dock_state);
	input_report_switch(acer_wmi_input_dev, SW_TABLET_MODE, sw_tablet_mode);
	input_sync(acer_wmi_input_dev);
}

/*
 * Rfkill devices
 */
static void acer_rfkill_update(struct work_struct *ignored);
static DECLARE_DELAYED_WORK(acer_rfkill_work, acer_rfkill_update);
static void acer_rfkill_update(struct work_struct *ignored)
{
	u32 state;
	acpi_status status;

	if (has_cap(ACER_CAP_WIRELESS)) {
		status = get_u32(&state, ACER_CAP_WIRELESS);
		if (ACPI_SUCCESS(status)) {
			if (quirks->wireless == 3)
				rfkill_set_hw_state(wireless_rfkill, !state);
			else
				rfkill_set_sw_state(wireless_rfkill, !state);
		}
	}

	if (has_cap(ACER_CAP_BLUETOOTH)) {
		status = get_u32(&state, ACER_CAP_BLUETOOTH);
		if (ACPI_SUCCESS(status))
			rfkill_set_sw_state(bluetooth_rfkill, !state);
	}

	if (has_cap(ACER_CAP_THREEG) && wmi_has_guid(WMID_GUID3)) {
		status = get_u32(&state, ACER_WMID3_GDS_THREEG);
		if (ACPI_SUCCESS(status))
			rfkill_set_sw_state(threeg_rfkill, !state);
	}

	schedule_delayed_work(&acer_rfkill_work, round_jiffies_relative(HZ));
}

static int acer_rfkill_set(void *data, bool blocked)
{
	acpi_status status;
	u32 cap = (unsigned long)data;

	if (rfkill_inited) {
		status = set_u32(!blocked, cap);
		if (ACPI_FAILURE(status))
			return -ENODEV;
	}

	return 0;
}

static const struct rfkill_ops acer_rfkill_ops = {
	.set_block = acer_rfkill_set,
};

static struct rfkill *acer_rfkill_register(struct device *dev,
					   enum rfkill_type type,
					   char *name, u32 cap)
{
	int err;
	struct rfkill *rfkill_dev;
	u32 state;
	acpi_status status;

	rfkill_dev = rfkill_alloc(name, dev, type,
				  &acer_rfkill_ops,
				  (void *)(unsigned long)cap);
	if (!rfkill_dev)
		return ERR_PTR(-ENOMEM);

	status = get_u32(&state, cap);

	err = rfkill_register(rfkill_dev);
	if (err) {
		rfkill_destroy(rfkill_dev);
		return ERR_PTR(err);
	}

	if (ACPI_SUCCESS(status))
		rfkill_set_sw_state(rfkill_dev, !state);

	return rfkill_dev;
}

static int acer_rfkill_init(struct device *dev)
{
	int err;

	if (has_cap(ACER_CAP_WIRELESS)) {
		wireless_rfkill = acer_rfkill_register(dev, RFKILL_TYPE_WLAN,
			"acer-wireless", ACER_CAP_WIRELESS);
		if (IS_ERR(wireless_rfkill)) {
			err = PTR_ERR(wireless_rfkill);
			goto error_wireless;
		}
	}

	if (has_cap(ACER_CAP_BLUETOOTH)) {
		bluetooth_rfkill = acer_rfkill_register(dev,
			RFKILL_TYPE_BLUETOOTH, "acer-bluetooth",
			ACER_CAP_BLUETOOTH);
		if (IS_ERR(bluetooth_rfkill)) {
			err = PTR_ERR(bluetooth_rfkill);
			goto error_bluetooth;
		}
	}

	if (has_cap(ACER_CAP_THREEG)) {
		threeg_rfkill = acer_rfkill_register(dev,
			RFKILL_TYPE_WWAN, "acer-threeg",
			ACER_CAP_THREEG);
		if (IS_ERR(threeg_rfkill)) {
			err = PTR_ERR(threeg_rfkill);
			goto error_threeg;
		}
	}

	rfkill_inited = true;

	if ((ec_raw_mode || !wmi_has_guid(ACERWMID_EVENT_GUID)) &&
	    has_cap(ACER_CAP_WIRELESS | ACER_CAP_BLUETOOTH | ACER_CAP_THREEG))
		schedule_delayed_work(&acer_rfkill_work,
			round_jiffies_relative(HZ));

	return 0;

error_threeg:
	if (has_cap(ACER_CAP_BLUETOOTH)) {
		rfkill_unregister(bluetooth_rfkill);
		rfkill_destroy(bluetooth_rfkill);
	}
error_bluetooth:
	if (has_cap(ACER_CAP_WIRELESS)) {
		rfkill_unregister(wireless_rfkill);
		rfkill_destroy(wireless_rfkill);
	}
error_wireless:
	return err;
}

static void acer_rfkill_exit(void)
{
	if ((ec_raw_mode || !wmi_has_guid(ACERWMID_EVENT_GUID)) &&
	    has_cap(ACER_CAP_WIRELESS | ACER_CAP_BLUETOOTH | ACER_CAP_THREEG))
		cancel_delayed_work_sync(&acer_rfkill_work);

	if (has_cap(ACER_CAP_WIRELESS)) {
		rfkill_unregister(wireless_rfkill);
		rfkill_destroy(wireless_rfkill);
	}

	if (has_cap(ACER_CAP_BLUETOOTH)) {
		rfkill_unregister(bluetooth_rfkill);
		rfkill_destroy(bluetooth_rfkill);
	}

	if (has_cap(ACER_CAP_THREEG)) {
		rfkill_unregister(threeg_rfkill);
		rfkill_destroy(threeg_rfkill);
	}
}

static void acer_wmi_notify(
#if RTLNX_VER_MIN(6, 12, 0)
	union acpi_object *obj
#else
	u32 value
#endif
	, void *context)
{
	struct event_return_value return_value;
	u16 device_state;
	const struct key_entry *key;
	u32 scancode;

#if RTLNX_VER_MAX(6, 12, 0)
	struct acpi_buffer response = { ACPI_ALLOCATE_BUFFER, NULL };
	acpi_status status = wmi_get_event_data(value, &response);
	if (status != AE_OK) {
		pr_warn("bad event status 0x%x\n", status);
		return;
	}
	union acpi_object *obj = (union acpi_object *)response.pointer;
#endif

	if (!obj)
		return;
	if (obj->type != ACPI_TYPE_BUFFER) {
		pr_warn("Unknown response received %d\n", obj->type);
#if RTLNX_VER_MAX(6, 12, 0)
		kfree(obj);
#endif
		return;
	}
	if (obj->buffer.length != 8) {
		pr_warn("Unknown buffer length %d\n", obj->buffer.length);
#if RTLNX_VER_MAX(6, 12, 0)
		kfree(obj);
#endif
		return;
	}

	return_value = *((struct event_return_value *)obj->buffer.pointer);
#if RTLNX_VER_MAX(6, 12, 0)
	kfree(obj);
#endif

	switch (return_value.function) {
	case WMID_HOTKEY_EVENT:
		device_state = return_value.device_state;
		pr_debug("device state: 0x%x\n", device_state);

		key = sparse_keymap_entry_from_scancode(acer_wmi_input_dev,
							return_value.key_num);
		if (!key) {
			pr_warn("Unknown key number - 0x%x\n",
				return_value.key_num);
		} else {
			scancode = return_value.key_num;
			switch (key->keycode) {
			case KEY_WLAN:
			case KEY_BLUETOOTH:
				if (has_cap(ACER_CAP_WIRELESS))
					rfkill_set_sw_state(wireless_rfkill,
						!(device_state & ACER_WMID3_GDS_WIRELESS));
				if (has_cap(ACER_CAP_THREEG))
					rfkill_set_sw_state(threeg_rfkill,
						!(device_state & ACER_WMID3_GDS_THREEG));
				if (has_cap(ACER_CAP_BLUETOOTH))
					rfkill_set_sw_state(bluetooth_rfkill,
						!(device_state & ACER_WMID3_GDS_BLUETOOTH));
				break;
			case KEY_TOUCHPAD_TOGGLE:
				scancode = (device_state & ACER_WMID3_GDS_TOUCHPAD) ?
						KEY_TOUCHPAD_ON : KEY_TOUCHPAD_OFF;
			}
			sparse_keymap_report_event(acer_wmi_input_dev, scancode, 1, true);
		}
		break;
	case WMID_ACCEL_OR_KBD_DOCK_EVENT:
		acer_gsensor_event();
		acer_kbd_dock_event(&return_value);
		break;
	case WMID_GAMING_TURBO_KEY_EVENT:
		if (return_value.key_num == 0x1) {
			/*
			 * This is the macro toggle key on Acer Predator
			 * laptops (it switches colors and selects which
			 * events are generated by the actual macro keys,
			 * key_num = 0x2)
			 */
			if(return_value.device_state >= 1 && return_value.device_state <= 3)
				macro_key_state = return_value.device_state - 1;
			else
				pr_warn("macro key state %d requested (only values 1 to 3 are known)\n", return_value.device_state);
			break;
		}
		else if (return_value.key_num == 0x2) {
			if(return_value.device_state >= 1 && return_value.device_state <= 5)
				sparse_keymap_report_event(acer_wmi_input_dev, 0xda00 + (macro_key_state<<4) + return_value.device_state-1, 1, true);
			else
				pr_warn("macro key %d pressed (only 1 to 5 are known)\n", return_value.device_state);
			break;
		}
		else if (return_value.key_num == 0x4)
			acer_toggle_turbo();
		else if (return_value.key_num == 0x5 && has_cap(ACER_CAP_PLATFORM_PROFILE))
			acer_thermal_profile_change();
		break;
	default:
		pr_warn("Unknown function number - %d - %d\n",
			return_value.function, return_value.key_num);
		break;
	}
}

static acpi_status __init
wmid3_set_function_mode(struct func_input_params *params,
			struct func_return_value *return_value)
{
	acpi_status status;
	union acpi_object *obj;

	struct acpi_buffer input = { sizeof(struct func_input_params), params };
	struct acpi_buffer output = { ACPI_ALLOCATE_BUFFER, NULL };

	status = wmi_evaluate_method(WMID_GUID3, 0, 0x1, &input, &output);
	if (ACPI_FAILURE(status))
		return status;

	obj = output.pointer;

	if (!obj)
		return AE_ERROR;
	else if (obj->type != ACPI_TYPE_BUFFER) {
		kfree(obj);
		return AE_ERROR;
	}
	if (obj->buffer.length != 4) {
		pr_warn("Unknown buffer length %d\n", obj->buffer.length);
		kfree(obj);
		return AE_ERROR;
	}

	*return_value = *((struct func_return_value *)obj->buffer.pointer);
	kfree(obj);

	return status;
}

static int __init acer_wmi_enable_ec_raw(void)
{
	struct func_return_value return_value;
	acpi_status status;
	struct func_input_params params = {
		.function_num = 0x1,
		.commun_devices = 0xFFFF,
		.devices = 0xFFFF,
		.app_status = 0x00,		/* Launch Manager Deactive */
		.app_mask = 0x01,
	};

	status = wmid3_set_function_mode(&params, &return_value);

	if (return_value.error_code || return_value.ec_return_value)
		pr_warn("Enabling EC raw mode failed: 0x%x - 0x%x\n",
			return_value.error_code,
			return_value.ec_return_value);
	else
		pr_info("Enabled EC raw mode\n");

	return status;
}

static int __init acer_wmi_enable_lm(void)
{
	struct func_return_value return_value;
	acpi_status status;
	struct func_input_params params = {
		.function_num = 0x1,
		.commun_devices = 0xFFFF,
		.devices = 0xFFFF,
		.app_status = 0x01,            /* Launch Manager Active */
		.app_mask = 0x01,
	};

	status = wmid3_set_function_mode(&params, &return_value);

	if (return_value.error_code || return_value.ec_return_value)
		pr_warn("Enabling Launch Manager failed: 0x%x - 0x%x\n",
			return_value.error_code,
			return_value.ec_return_value);

	return status;
}

static int __init acer_wmi_enable_rf_button(void)
{
	struct func_return_value return_value;
	acpi_status status;
	struct func_input_params params = {
		.function_num = 0x1,
		.commun_devices = 0xFFFF,
		.devices = 0xFFFF,
		.app_status = 0x10,            /* RF Button Active */
		.app_mask = 0x10,
	};

	status = wmid3_set_function_mode(&params, &return_value);

	if (return_value.error_code || return_value.ec_return_value)
		pr_warn("Enabling RF Button failed: 0x%x - 0x%x\n",
			return_value.error_code,
			return_value.ec_return_value);

	return status;
}

static int __init acer_wmi_accel_setup(void)
{
	struct acpi_device *adev;
	int err;

	adev = acpi_dev_get_first_match_dev("BST0001", NULL, -1);
	if (!adev)
		return -ENODEV;

	gsensor_handle = acpi_device_handle(adev);
	acpi_dev_put(adev);

	acer_wmi_accel_dev = input_allocate_device();
	if (!acer_wmi_accel_dev)
		return -ENOMEM;

	acer_wmi_accel_dev->open = acer_gsensor_open;

	acer_wmi_accel_dev->name = "Acer BMA150 accelerometer";
	acer_wmi_accel_dev->phys = "wmi/input1";
	acer_wmi_accel_dev->id.bustype = BUS_HOST;
	acer_wmi_accel_dev->evbit[0] = BIT_MASK(EV_ABS);
	input_set_abs_params(acer_wmi_accel_dev, ABS_X, -16384, 16384, 0, 0);
	input_set_abs_params(acer_wmi_accel_dev, ABS_Y, -16384, 16384, 0, 0);
	input_set_abs_params(acer_wmi_accel_dev, ABS_Z, -16384, 16384, 0, 0);

	err = input_register_device(acer_wmi_accel_dev);
	if (err)
		goto err_free_dev;

	return 0;

err_free_dev:
	input_free_device(acer_wmi_accel_dev);
	return err;
}

static int __init acer_wmi_input_setup(void)
{
	acpi_status status;
	int err;

	acer_wmi_input_dev = input_allocate_device();
	if (!acer_wmi_input_dev)
		return -ENOMEM;

	acer_wmi_input_dev->name = "Acer WMI hotkeys";
	acer_wmi_input_dev->phys = "wmi/input0";
	acer_wmi_input_dev->id.bustype = BUS_HOST;

	err = sparse_keymap_setup(acer_wmi_input_dev, acer_wmi_keymap, NULL);
	if (err)
		goto err_free_dev;

	if (has_cap(ACER_CAP_KBD_DOCK))
		input_set_capability(acer_wmi_input_dev, EV_SW, SW_TABLET_MODE);

	status = wmi_install_notify_handler(ACERWMID_EVENT_GUID,
						acer_wmi_notify, NULL);
	if (ACPI_FAILURE(status)) {
		err = -EIO;
		goto err_free_dev;
	}

	if (has_cap(ACER_CAP_KBD_DOCK))
		acer_kbd_dock_get_initial_state();

	err = input_register_device(acer_wmi_input_dev);
	if (err)
		goto err_uninstall_notifier;

	return 0;

err_uninstall_notifier:
	wmi_remove_notify_handler(ACERWMID_EVENT_GUID);
err_free_dev:
	input_free_device(acer_wmi_input_dev);
	return err;
}

static void acer_wmi_input_destroy(void)
{
	wmi_remove_notify_handler(ACERWMID_EVENT_GUID);
	input_unregister_device(acer_wmi_input_dev);
}

/*
 * debugfs functions
 */
static u32 get_wmid_devices(void)
{
	struct acpi_buffer out = {ACPI_ALLOCATE_BUFFER, NULL};
	union acpi_object *obj;
	acpi_status status;
	u32 devices = 0;

	status = wmi_query_block(WMID_GUID2, 0, &out);
	if (ACPI_FAILURE(status))
		return 0;

	obj = (union acpi_object *) out.pointer;
	if (obj) {
		if (obj->type == ACPI_TYPE_BUFFER &&
			(obj->buffer.length == sizeof(u32) ||
			obj->buffer.length == sizeof(u64))) {
			devices = *((u32 *) obj->buffer.pointer);
		} else if (obj->type == ACPI_TYPE_INTEGER) {
			devices = (u32) obj->integer.value;
		}
	}

	kfree(out.pointer);
	return devices;
}

static int acer_wmi_hwmon_init(void);

/*
 * Platform device
 */
static int acer_platform_probe(struct platform_device *device)
{
	u8 supported_profiles;
	int err;

	if (has_cap(ACER_CAP_MAILLED)) {
		err = acer_led_init(&device->dev);
		if (err)
			goto error_mailled;
	}

	if (has_cap(ACER_CAP_BRIGHTNESS)) {
		err = acer_backlight_init(&device->dev);
		if (err)
			goto error_brightness;
	}

	err = acer_rfkill_init(&device->dev);
	if (err)
		goto error_rfkill;

	if (has_cap(ACER_CAP_PLATFORM_PROFILE)) {
		#if RTLNX_VER_MIN(6, 14, 0)
		err = acer_platform_profile_setup(device);
		#else
		err = acer_platform_profile_setup();
		#endif
		if (err)
			goto error_platform_profile;
	}

	if (has_cap(ACER_CAP_FAN_SPEED_READ)) {
		err = acer_wmi_hwmon_init();
		if (err)
			goto error_hwmon;
	}

	/* Best-effort - see the comment above turbo_state_show(). Not part of
	 * the probe error-goto chain on purpose: this attribute is a bonus,
	 * not something anything else here depends on. */
	if (device_create_file(&device->dev, &dev_attr_turbo_state))
		dev_warn(&device->dev, "failed to create turbo_state sysfs attribute\n");
	acer_sync_turbo_state();

	/* Best-effort too - see the comment above backlight_timeout_show(). */
	if (device_create_file(&device->dev, &dev_attr_backlight_timeout))
		dev_warn(&device->dev, "failed to create backlight_timeout sysfs attribute\n");

	/*
	 * CoolBoost: created only when the firmware answers the WMI read with
	 * status 0, see coolboost_show(). Read-only probe.
	 */
	{
		bool coolboost_on;

		if (wmi_has_guid(WMID_GUID3) && !acer_coolboost_get(&coolboost_on)) {
			if (device_create_file(&device->dev, &dev_attr_coolboost))
				dev_warn(&device->dev,
					 "failed to create coolboost sysfs attribute\n");
		}
	}

	/*
	 * Read only, and only where the quirk asks for it (PH317-56, issue
	 * #104). Created without calling the firmware: the read happens when
	 * userspace opens the file, so binding the driver sends nothing new.
	 */
	if (quirks->wmi_fan_behavior_read &&
	    device_create_file(&device->dev, &dev_attr_fan_behavior))
		dev_warn(&device->dev, "failed to create fan_behavior sysfs attribute\n");

	/*
	 * Rear cover logo: model-gated and exposed only after a successful
	 * read-only firmware probe. No lighting writes during driver binding.
	 */
	if (dmi_match(DMI_SYS_VENDOR, "Acer") &&
	    dmi_match(DMI_PRODUCT_NAME, "Predator PHN16-72") &&
	    wmi_has_guid(WMID_GUID4)) {
		u8 reply[6];

		if (!cover_logo_read(reply) &&
		    device_create_file(&device->dev, &dev_attr_cover_logo))
			dev_warn(&device->dev,
				 "failed to create cover_logo sysfs attribute\n");
	}

	/*
	 * GPU mux: created only when the firmware answers the read with a valid
	 * mode, see discrete_gpu_mode_show().
	 */
	{
		u8 gpu_mode;

		if (!WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_GPU_MODE, &gpu_mode) &&
		    (gpu_mode == ACER_GPU_MODE_HYBRID || gpu_mode == ACER_GPU_MODE_DISCRETE)) {
			if (device_create_file(&device->dev, &dev_attr_discrete_gpu_mode))
				dev_warn(&device->dev,
					 "failed to create discrete_gpu_mode sysfs attribute\n");
		}
	}

	/*
	 * Gated on the machine actually answering the WMI call, unlike the two
	 * above: creating these unconditionally puts two attributes on every
	 * Acer laptop the driver binds to - Aspire and Swift included - that can
	 * only ever return an error, and userspace has no way to tell "this
	 * machine has no thermal profiles" from "the read failed this time".
	 * One probe answers that once, at bind.
	 */
	if (!WMID_gaming_get_misc_setting(ACER_WMID_MISC_SETTING_SUPPORTED_PROFILES,
					  &supported_profiles)) {
		if (device_create_file(&device->dev, &dev_attr_thermal_profile))
			dev_warn(&device->dev,
				 "failed to create thermal_profile sysfs attribute\n");
		if (device_create_file(&device->dev, &dev_attr_thermal_profile_supported))
			dev_warn(&device->dev,
				 "failed to create thermal_profile_supported sysfs attribute\n");
		/*
		 * Only the predator_v4 path in acer_thermal_profile_change()
		 * consults a user-defined cycle, so exposing these anywhere
		 * else would accept a cycle the mode key then ignores. Their
		 * presence is also what userspace checks before offering the
		 * editor at all.
		 */
		if (quirks->predator_v4) {
			if (device_create_file(&device->dev, &dev_attr_mode_cycle_ac))
				dev_warn(&device->dev,
					 "failed to create mode_cycle_ac sysfs attribute\n");
			if (device_create_file(&device->dev,
					       &dev_attr_mode_cycle_battery))
				dev_warn(&device->dev,
					 "failed to create mode_cycle_battery sysfs attribute\n");
		}
	}

	return 0;

	error_hwmon:
	error_platform_profile:
		acer_rfkill_exit();
	error_rfkill:
		if (has_cap(ACER_CAP_BRIGHTNESS))
			acer_backlight_exit();
	error_brightness:
		if (has_cap(ACER_CAP_MAILLED))
			acer_led_exit();
	error_mailled:
		return err;
}

static void acer_platform_remove(struct platform_device *device)
{
	device_remove_file(&device->dev, &dev_attr_turbo_state);
	device_remove_file(&device->dev, &dev_attr_backlight_timeout);
	device_remove_file(&device->dev, &dev_attr_coolboost);
	device_remove_file(&device->dev, &dev_attr_discrete_gpu_mode);
	device_remove_file(&device->dev, &dev_attr_thermal_profile);
	device_remove_file(&device->dev, &dev_attr_thermal_profile_supported);
	device_remove_file(&device->dev, &dev_attr_fan_behavior);
	device_remove_file(&device->dev, &dev_attr_cover_logo);
	/* No-ops when predator_v4 was false and these were never created. */
	device_remove_file(&device->dev, &dev_attr_mode_cycle_ac);
	device_remove_file(&device->dev, &dev_attr_mode_cycle_battery);

	if (has_cap(ACER_CAP_MAILLED))
		acer_led_exit();
	if (has_cap(ACER_CAP_BRIGHTNESS))
		acer_backlight_exit();

	acer_platform_profile_teardown();

	acer_rfkill_exit();
}

#ifdef CONFIG_PM_SLEEP
static int acer_suspend(struct device *dev)
{
	u32 value;
	struct acer_data *data = &interface->data;

	if (!data)
		return -ENOMEM;

	if (has_cap(ACER_CAP_MAILLED)) {
		get_u32(&value, ACER_CAP_MAILLED);
		set_u32(LED_OFF, ACER_CAP_MAILLED);
		data->mailled = value;
	}

	if (has_cap(ACER_CAP_BRIGHTNESS)) {
		get_u32(&value, ACER_CAP_BRIGHTNESS);
		data->brightness = value;
	}

	return 0;
}

static int acer_resume(struct device *dev)
{
	struct acer_data *data = &interface->data;

	/*
	 * Resume, thaw and restore all land here. After a hibernate restore
	 * the EC's bar zone enables need not match the byte this driver last
	 * sent, so the next light bar write sends method 2 again.
	 */
	mutex_lock(&lightbar_lock);
	lightbar_zones_sent = -1;
	lightbar_read_valid = false;
	mutex_unlock(&lightbar_lock);

	if (!data)
		return -ENOMEM;

	if (has_cap(ACER_CAP_MAILLED))
		set_u32(data->mailled, ACER_CAP_MAILLED);

	if (has_cap(ACER_CAP_BRIGHTNESS))
		set_u32(data->brightness, ACER_CAP_BRIGHTNESS);

	if (acer_wmi_accel_dev)
		acer_gsensor_init();

	acer_sync_turbo_state();

	return 0;
}
#else
#define acer_suspend	NULL
#define acer_resume	NULL
#endif

static SIMPLE_DEV_PM_OPS(acer_pm, acer_suspend, acer_resume);

static void acer_platform_shutdown(struct platform_device *device)
{
	struct acer_data *data = &interface->data;

	if (!data)
		return;

	if (has_cap(ACER_CAP_MAILLED))
		set_u32(LED_OFF, ACER_CAP_MAILLED);
}

static struct platform_driver acer_platform_driver = {
		.driver = {
				.name = "acer-wmi",
				.pm = &acer_pm,
		},
		.probe = acer_platform_probe,
		#if RTLNX_VER_MIN(6, 14, 0)
		.remove = acer_platform_remove,
		#else
		.remove = (void*)acer_platform_remove,
		#endif
		.shutdown = acer_platform_shutdown,
};

static struct platform_device *acer_platform_device;

static void acer_thermal_profile_notify(void)
{
	if (acer_platform_device)
		sysfs_notify(&acer_platform_device->dev.kobj, NULL, "thermal_profile");
}

/*
 * Root-only probe for the gaming backlight methods (20 set / 21 get).
 *
 * Method 21 (GetGamingKBBacklight) is declared by the firmware - the WMBH
 * dispatcher's Case(0x15) returns the 16-byte BHLK buffer - but no driver has
 * ever called it, so the field layout of method 20's payload has only ever
 * been inferred from Windows DLLs. Everything behind WMBH runs in SMM, so the
 * ACPI tables cannot answer it either; writing a frame and reading back what
 * the firmware actually stored is the only way to see the real layout.
 *
 * `gkbbl_set`: write 16 space/comma-separated hex bytes -> method 20.
 * `gkbbl_get`: write a u64 selector to choose the argument, then read the
 *              method-21 reply as hex.
 * Both are 0600 under debugfs (root only) and only reach firmware-validated
 * WMI methods - the same method 20 the RGB paths already use - never a raw
 * EC offset write.
 */
#define GKBBL_PROBE_MAX 64

static u8 gkbbl_probe_out[GKBBL_PROBE_MAX];
static size_t gkbbl_probe_out_len;
static u64 gkbbl_probe_get_arg;
static acpi_status gkbbl_probe_status = AE_OK;
/*
 * Which WMI method the probe files talk to. Defaults to the gaming backlight
 * pair (20 set / 21 get); the light bar has three zones and per-zone control
 * is not in method 20's frame, so reaching methods 6/7 (SetGamingRgbKb /
 * GetGamingRgbKb) and friends has to be possible without a rebuild.
 */
static u32 gkbbl_probe_method = ACER_WMID_SET_GAMINGKBBL_METHODID;
static u32 gkbbl_probe_get_method = ACER_WMID_GET_GAMINGKBBL_METHODID;

static acpi_status WMI_gaming_execute_buffer_out(u32 method_id, u64 in)
{
	struct acpi_buffer input = { (acpi_size)sizeof(in), (void *)(&in) };
	struct acpi_buffer result = { ACPI_ALLOCATE_BUFFER, NULL };
	union acpi_object *obj;
	acpi_status status;

	status = wmi_evaluate_method(WMID_GUID4, 0, method_id, &input, &result);
	gkbbl_probe_out_len = 0;
	if (ACPI_FAILURE(status))
		return status;

	obj = result.pointer;
	if (obj && obj->type == ACPI_TYPE_BUFFER && obj->buffer.pointer) {
		gkbbl_probe_out_len = min_t(size_t, obj->buffer.length,
					    GKBBL_PROBE_MAX);
		memcpy(gkbbl_probe_out, obj->buffer.pointer,
		       gkbbl_probe_out_len);
	} else if (obj && obj->type == ACPI_TYPE_INTEGER) {
		u64 value = obj->integer.value;

		gkbbl_probe_out_len = sizeof(value);
		memcpy(gkbbl_probe_out, &value, sizeof(value));
	}
	kfree(result.pointer);
	return status;
}

static ssize_t gkbbl_probe_set_write(struct file *file,
				     const char __user *buf, size_t count,
				     loff_t *ppos)
{
	u8 payload[GKBBL_PROBE_MAX] = {0};
	char line[256];
	char *cursor, *token;
	unsigned int index = 0;
	u32 result = 0;
	acpi_status status;

	if (count >= sizeof(line))
		return -EINVAL;
	if (copy_from_user(line, buf, count))
		return -EFAULT;
	line[count] = '\0';

	cursor = line;
	while ((token = strsep(&cursor, " ,\t\n")) != NULL) {
		u8 value;

		if (!*token)
			continue;
		if (index >= GKBBL_PROBE_MAX)
			return -E2BIG;
		if (kstrtou8(token, 16, &value))
			return -EINVAL;
		payload[index++] = value;
	}
	if (!index)
		return -EINVAL;

	status = WMI_gaming_execute_u8_array(gkbbl_probe_method, payload,
					     index, &result);
	gkbbl_probe_status = status;
	pr_info("gkbbl_probe method=%u len=%u payload=%*ph -> %s ret=0x%x\n",
		gkbbl_probe_method, index, index, payload,
		acpi_format_exception(status), result);
	return ACPI_FAILURE(status) ? -EIO : count;
}

static const struct file_operations gkbbl_probe_set_fops = {
	.owner = THIS_MODULE,
	.write = gkbbl_probe_set_write,
};

static int gkbbl_probe_get_show(struct seq_file *s, void *data)
{
	acpi_status status;
	size_t i;

	status = WMI_gaming_execute_buffer_out(gkbbl_probe_get_method,
					       gkbbl_probe_get_arg);
	seq_printf(s, "method=%u arg=0x%llx status=%s len=%zu\n",
		   gkbbl_probe_get_method, gkbbl_probe_get_arg,
		   acpi_format_exception(status), gkbbl_probe_out_len);
	for (i = 0; i < gkbbl_probe_out_len; i++)
		seq_printf(s, "%02x%s", gkbbl_probe_out[i],
			   (i + 1 == gkbbl_probe_out_len) ? "\n" : " ");
	return 0;
}

DEFINE_SHOW_ATTRIBUTE(gkbbl_probe_get);

static void remove_debugfs(void)
{
	debugfs_remove_recursive(interface->debug.root);
}

static void __init create_debugfs(void)
{
	interface->debug.root = debugfs_create_dir("acer-wmi", NULL);

	debugfs_create_u32("devices", S_IRUGO, interface->debug.root,
			   &interface->debug.wmid_devices);

	/*
	 * Gaming-lighting probe. Root-only (debugfs itself is 0700), and
	 * only where WMID_GUID4 exists at all - on any other Acer these
	 * would be five files whose every method call can only fail.
	 *
	 * Note that reading gkbbl_get is not passive: it evaluates a WMI
	 * method, which traps to SMM. That is deliberate for a probe, but it
	 * means a root process that walks all of debugfs (a diagnostic
	 * collector, a fuzzer) triggers firmware calls. Kept behind the GUID
	 * check so that surface does not exist on hardware it cannot serve.
	 */
	if (wmi_has_guid(WMID_GUID4)) {
		debugfs_create_file("gkbbl_set", 0200, interface->debug.root,
				    NULL, &gkbbl_probe_set_fops);
		debugfs_create_file("gkbbl_get", 0400, interface->debug.root,
				    NULL, &gkbbl_probe_get_fops);
		debugfs_create_x64("gkbbl_get_arg", 0600, interface->debug.root,
				   &gkbbl_probe_get_arg);
		debugfs_create_u32("gkbbl_method", 0600, interface->debug.root,
				   &gkbbl_probe_method);
		debugfs_create_u32("gkbbl_get_method", 0600,
				   interface->debug.root,
				   &gkbbl_probe_get_method);
	}
}

#if RTLNX_VER_MIN(6, 14, 0)
/* hwmon pwm channel -> WMI gaming fan id / behavior bitmap (0=CPU, 1=GPU) */
static const enum acer_wmi_gaming_fan_id acer_wmi_fan_channel_to_fan_id[] = {
	[0] = ACER_WMID_CPU_FAN,
	[1] = ACER_WMID_GPU_FAN,
};

static const u16 acer_wmi_fan_channel_to_fan_bitmap[] = {
	[0] = ACER_GAMING_FAN_BEHAVIOR_CPU,
	[1] = ACER_GAMING_FAN_BEHAVIOR_GPU,
};

/* pwm (0-255) <-> gaming fan speed (0-100%) */
static inline u8 acer_pwm_to_speed(long pwm)
{
	if (pwm < 0)
		pwm = 0;
	if (pwm > 255)
		pwm = 255;
	return (u8)((pwm * 100 + 127) / 255);
}

static inline long acer_speed_to_pwm(u8 speed)
{
	if (speed > 100)
		speed = 100;
	return ((long)speed * 255 + 50) / 100;
}
#endif /* RTLNX_VER_MIN(6, 14, 0) */

static umode_t acer_wmi_hwmon_is_visible(const void *data,
					 enum hwmon_sensor_types type, u32 attr,
					 int channel)
{
	switch (type) {
#if RTLNX_VER_MIN(6, 14, 0)
	case hwmon_pwm:
		if (has_cap(ACER_CAP_PWM) &&
		    channel < ARRAY_SIZE(acer_wmi_fan_channel_to_fan_id))
			return 0644;
		break;
#endif
	case hwmon_fan:
		if (acer_get_fan_speed(channel) >= 0)
			return 0444;
		break;
	default:
		return 0;
	}

	return 0;
}

static int acer_wmi_hwmon_read(struct device *dev, enum hwmon_sensor_types type,
			       u32 attr, int channel, long *val)
{
	int ret;

	switch (type) {
	case hwmon_fan:
		ret = acer_get_fan_speed(channel);
		if (ret < 0)
			return ret;
		*val = ret;
		break;
#if RTLNX_VER_MIN(6, 14, 0)
	case hwmon_pwm: {
		enum acer_wmi_gaming_fan_mode mode;
		u16 fan_bitmap;
		u8 fan, speed;

		if (channel >= ARRAY_SIZE(acer_wmi_fan_channel_to_fan_id))
			return -EOPNOTSUPP;
		switch (attr) {
		case hwmon_pwm_input:
			fan = acer_wmi_fan_channel_to_fan_id[channel];
			ret = WMID_gaming_get_gaming_fan_speed(fan, &speed);
			if (ret < 0)
				return ret;
			*val = acer_speed_to_pwm(speed);
			return 0;
		case hwmon_pwm_enable:
			fan_bitmap = acer_wmi_fan_channel_to_fan_bitmap[channel];
			ret = WMID_gaming_get_fan_behavior(fan_bitmap, &mode);
			if (ret < 0)
				return ret;
			switch (mode) {
			case ACER_WMID_FAN_MODE_AUTO:
				*val = 2;
				return 0;
			case ACER_WMID_FAN_MODE_TURBO:
				*val = 0;
				return 0;
			case ACER_WMID_FAN_MODE_CUSTOM:
				*val = 1;
				return 0;
			default:
				return -ENXIO;
			}
		default:
			return -EOPNOTSUPP;
		}
	}
#endif
	default:
		return -EOPNOTSUPP;
	}

	return 0;
}

#if RTLNX_VER_MIN(6, 14, 0)
static int acer_wmi_hwmon_write(struct device *dev, enum hwmon_sensor_types type,
				u32 attr, int channel, long val)
{
	enum acer_wmi_gaming_fan_mode mode;
	u16 fan_bitmap;
	u8 fan, speed;

	switch (type) {
	case hwmon_pwm:
		if (channel >= ARRAY_SIZE(acer_wmi_fan_channel_to_fan_id))
			return -EOPNOTSUPP;
		switch (attr) {
		case hwmon_pwm_input:
			fan = acer_wmi_fan_channel_to_fan_id[channel];
			speed = acer_pwm_to_speed(val);
			return WMID_gaming_set_gaming_fan_speed(fan, speed);
		case hwmon_pwm_enable:
			fan_bitmap = acer_wmi_fan_channel_to_fan_bitmap[channel];
			switch (val) {
			case 0:
				mode = ACER_WMID_FAN_MODE_TURBO;
				break;
			case 1:
				mode = ACER_WMID_FAN_MODE_CUSTOM;
				break;
			case 2:
				mode = ACER_WMID_FAN_MODE_AUTO;
				break;
			default:
				return -EINVAL;
			}
			return WMID_gaming_set_fan_behavior(fan_bitmap, mode);
		default:
			return -EOPNOTSUPP;
		}
	default:
		return -EOPNOTSUPP;
	}
}
#endif /* RTLNX_VER_MIN(6, 14, 0) */

static const struct hwmon_channel_info *const acer_wmi_hwmon_info[] = {
	HWMON_CHANNEL_INFO(fan, HWMON_F_INPUT, HWMON_F_INPUT),
#if RTLNX_VER_MIN(6, 14, 0)
	HWMON_CHANNEL_INFO(pwm,
			   HWMON_PWM_INPUT | HWMON_PWM_ENABLE,
			   HWMON_PWM_INPUT | HWMON_PWM_ENABLE),
#endif
	NULL
};

static const struct hwmon_ops acer_wmi_hwmon_ops = {
	.read = acer_wmi_hwmon_read,
#if RTLNX_VER_MIN(6, 14, 0)
	.write = acer_wmi_hwmon_write,
#endif
	.is_visible = acer_wmi_hwmon_is_visible,
};

static const struct hwmon_chip_info acer_wmi_hwmon_chip_info = {
	.ops = &acer_wmi_hwmon_ops,
	.info = acer_wmi_hwmon_info,
};

static int acer_wmi_hwmon_init(void)
{
	struct device *dev = &acer_platform_device->dev;
	struct device *hwmon;

	hwmon = devm_hwmon_device_register_with_info(dev, "acer",
						     &acer_platform_driver,
						     &acer_wmi_hwmon_chip_info,
						     NULL);

	if (IS_ERR(hwmon)) {
		dev_err(dev, "Could not register acer hwmon device\n");
		return PTR_ERR(hwmon);
	}

	return 0;
}

static int __init acer_wmi_init(void)
{
	int err;

	pr_info("Acer Laptop ACPI-WMI Extras\n");

	if (dmi_check_system(acer_blacklist)) {
		pr_info("Blacklisted hardware detected - not loading\n");
		return -ENODEV;
	}

	find_quirks();

	/*
	 * The AMW0_GUID1 wmi is not only found on Acer family but also other
	 * machines like Lenovo, Fujitsu and Medion. In the past days,
	 * acer-wmi driver handled those non-Acer machines by quirks list.
	 * But actually acer-wmi driver was loaded on any machines that have
	 * AMW0_GUID1. This behavior is strange because those machines should
	 * be supported by appropriate wmi drivers. e.g. fujitsu-laptop,
	 * ideapad-laptop. So, here checks the machine that has AMW0_GUID1
	 * should be in Acer/Gateway/Packard Bell white list, or it's already
	 * in the past quirk list.
	 */
	if (wmi_has_guid(AMW0_GUID1) &&
	    !dmi_check_system(amw0_whitelist) &&
	    quirks == &quirk_unknown) {
		pr_debug("Unsupported machine has AMW0_GUID1, unable to load\n");
		return -ENODEV;
	}

	/*
	 * Detect which ACPI-WMI interface we're using.
	 */
	if (wmi_has_guid(AMW0_GUID1) && wmi_has_guid(WMID_GUID1))
		interface = &AMW0_V2_interface;

	if (!wmi_has_guid(AMW0_GUID1) && wmi_has_guid(WMID_GUID1))
		interface = &wmid_interface;

	if (wmi_has_guid(WMID_GUID3)) {
		interface = &wmid_v2_interface;
		if (wmi_has_guid(WMID_GUID4))
			gaming_interface = &wmid_gaming_interface;
	}

	if (interface)
		dmi_walk(type_aa_dmi_decode, NULL);

	if (wmi_has_guid(WMID_GUID2) && interface) {
		if (!has_type_aa && ACPI_FAILURE(WMID_set_capabilities())) {
			pr_err("Unable to detect available WMID devices\n");
			return -ENODEV;
		}
		/* WMID always provides brightness methods */
		interface->capability |= ACER_CAP_BRIGHTNESS;
	} else if (!wmi_has_guid(WMID_GUID2) && interface && !has_type_aa && force_caps == -1) {
		pr_err("No WMID device detection method found\n");
		return -ENODEV;
	}

	if (wmi_has_guid(AMW0_GUID1) && !wmi_has_guid(WMID_GUID1)) {
		interface = &AMW0_interface;

		if (ACPI_FAILURE(AMW0_set_capabilities())) {
			pr_err("Unable to detect available AMW0 devices\n");
			return -ENODEV;
		}
	}

	if (wmi_has_guid(AMW0_GUID1))
		AMW0_find_mailled();

	if (!interface) {
		pr_err("No or unsupported WMI interface, unable to load\n");
		return -ENODEV;
	}

	set_quirks();

	if (acpi_video_get_backlight_type() != acpi_backlight_vendor)
		interface->capability &= ~ACER_CAP_BRIGHTNESS;

	if (wmi_has_guid(WMID_GUID3)) {
		interface->capability |= ACER_CAP_SET_FUNCTION_MODE;
		if (wmi_has_guid(WMID_GUID4)) {
			gaming_interface->capability |= ACER_CAP_GAMINGKB | ACER_CAP_GAMINGKB_STATIC;
			gaming_kbbl_cdev_init();
			gaming_kbbl_static_cdev_init();
			if (quirks->lightbar_zones)
				lightbar_cdev_init();
		}
	}

	if (force_caps != -1)
		interface->capability = force_caps;

	if (wmi_has_guid(WMID_GUID3) &&
	    (interface->capability & ACER_CAP_SET_FUNCTION_MODE)) {
		if (ACPI_FAILURE(acer_wmi_enable_rf_button()))
			pr_warn("Cannot enable RF Button Driver\n");

		if (ec_raw_mode) {
			if (ACPI_FAILURE(acer_wmi_enable_ec_raw())) {
				pr_err("Cannot enable EC raw mode\n");
				gaming_cdevs_exit();
				return -ENODEV;
			}
		} else if (ACPI_FAILURE(acer_wmi_enable_lm())) {
			pr_err("Cannot enable Launch Manager mode\n");
			gaming_cdevs_exit();
			return -ENODEV;
		}
	} else if (ec_raw_mode) {
		pr_info("No WMID EC raw mode enable method\n");
	}

	if (wmi_has_guid(ACERWMID_EVENT_GUID)) {
		err = acer_wmi_input_setup();
		if (err) {
			gaming_cdevs_exit();
			return err;
		}
		err = acer_wmi_accel_setup();
		if (err && err != -ENODEV)
			pr_warn("Cannot enable accelerometer\n");
	}

	/*
	 * Experimental (issue #4, PHN16-73), 2nd attempt: reordering this call
	 * after input/notify setup (1st attempt) did NOT fix the hotkey -
	 * confirmed 100% reproducible by the reporter (facer loaded = hotkey
	 * dead always, regardless of order; vanilla acer_wmi, which never
	 * calls this method at all = hotkey always works). So it's not about
	 * WHEN this runs, it's that it runs at all on this hardware.
	 *
	 * GetGamingSysInfo + "turn on all 4 zones" is only meaningful for the
	 * real WMI-driven 4-zone RGB keyboards (e.g. AN515-57). Hardware under
	 * the four_zone_kb quirk (PHN16-73 and similar) doesn't have a 4-zone
	 * WMI keyboard at all - its RGB is a single global color driven over
	 * I2C-HID (see hid_rgb.rs), completely bypassing this WMI method. So
	 * skip the call for that quirk instead of guessing about ordering.
	 */
	if (wmi_has_guid(WMID_GUID4) && !quirks->four_zone_kb)
		gaming_kbbl_poll_and_enable_zones();

	err = platform_driver_register(&acer_platform_driver);
	if (err) {
		pr_err("Unable to register platform driver\n");
		goto error_platform_register;
	}

	acer_platform_device = platform_device_alloc("acer-wmi", PLATFORM_DEVID_NONE);
	if (!acer_platform_device) {
		err = -ENOMEM;
		goto error_device_alloc;
	}

	err = platform_device_add(acer_platform_device);
	if (err)
		goto error_device_add;

	/*
	 * The debugfs root used to be created only alongside the WMID_GUID2
	 * "devices" dump, so on a machine without that GUID (PH16-71) nothing
	 * under debugfs existed at all - including the gaming-backlight probe,
	 * which depends on WMID_GUID4 instead.
	 */
	if (wmi_has_guid(WMID_GUID2))
		interface->debug.wmid_devices = get_wmid_devices();
	create_debugfs();

	/* Override any initial settings with values from the commandline */
	acer_commandline_init();

	return 0;

error_device_add:
	/*
	 * The WMI notify handler reads acer_platform_device
	 * (acer_thermal_profile_notify): remove it before the device goes,
	 * as acer_wmi_exit does.
	 */
	if (wmi_has_guid(ACERWMID_EVENT_GUID))
		acer_wmi_input_destroy();
	platform_device_put(acer_platform_device);
	acer_platform_device = NULL;
	platform_driver_unregister(&acer_platform_driver);
	goto error_input_gone;
error_device_alloc:
	platform_driver_unregister(&acer_platform_driver);
error_platform_register:
	if (wmi_has_guid(ACERWMID_EVENT_GUID))
		acer_wmi_input_destroy();
error_input_gone:
	if (acer_wmi_accel_dev)
		input_unregister_device(acer_wmi_accel_dev);
	gaming_cdevs_exit();

	return err;
}

static void __exit acer_wmi_exit(void)
{
	if (wmi_has_guid(ACERWMID_EVENT_GUID))
		acer_wmi_input_destroy();

	if (acer_wmi_accel_dev)
		input_unregister_device(acer_wmi_accel_dev);

	if (wmi_has_guid(WMID_GUID4))
		gaming_cdevs_exit();

	remove_debugfs();
	platform_device_unregister(acer_platform_device);
	platform_driver_unregister(&acer_platform_driver);

	pr_info("Acer Laptop WMI Extras unloaded\n");
}

module_init(acer_wmi_init);
module_exit(acer_wmi_exit);
