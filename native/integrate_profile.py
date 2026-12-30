"""Profile discovery and thread publication stay with the host."""
from hashlib import sha256

PINS = {
    'game_profile.c': '5d9e718b206aceaaf1e6993de0c4be2a01be9b092e5084c8350c753dd599719b',
    'game_profile.h': 'e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d',
}

BRIDGE = r'''
_Static_assert(sizeof(dm_game_t)==2456 && offsetof(dm_game_t,modules)==40 &&
               offsetof(dm_game_t,romfs_marker)==2240 && offsetof(dm_game_t,mem_39bit)==2328 &&
               offsetof(dm_game_t,nvn_api_minor)==2448 && DM_GAME_MAX_PROGS==16, "profile ABI");
extern int feo_profile(char *, size_t, dm_game_t *);
static int parse_text_locked(char **owner, const char *source) {
    if (!*owner) return 0;
    dm_game_t programs[DM_GAME_MAX_PROGS];
    for (int i=0; i<DM_GAME_MAX_PROGS; ++i) dm_game_default_fill(&programs[i]);
    int count = feo_profile(*owner, strlen(*owner), programs);
    if (count <= 0 || count > DM_GAME_MAX_PROGS) {
        fprintf(stderr, "[RED] game_profile: %s:%d: invalid or incomplete program data\n",
                source ? source : "<profile>", -count);
        return 0;
    }
    free(g_profile_text);
    g_profile_text = *owner;
    *owner = NULL;
    memcpy(g_progs, programs, (size_t)count * sizeof *programs);
    g_nprogs = count;
    g_loaded = g_loaded_from_file = 1;
    return 1;
}
'''

def apply(tree):
    host = tree/'dm/host'
    for name, expected in PINS.items():
        if sha256((host/name).read_bytes()).hexdigest() != expected:
            raise ValueError('Profile ABI changed')
    path = host/'game_profile.c'
    text = path.read_text()
    text = text[:text.index('typedef struct {')] + text[text.index('static dm_game_t g_progs'):]
    text = text[:text.index('static prof_pool_t')] + 'static char *g_profile_text;\n' + text[text.index('void dm_game_default_fill'):]
    text = text[:text.index('static int is_hex16')] + text[text.index('static char *read_file_text'):]
    text = text[:text.index('static int parse_text_locked')] + BRIDGE + text[text.index('static const dm_game_t *resolve_cur_locked'):]
    text = text.replace('parse_text_locked(text, path)', 'parse_text_locked(&text, path)')
    text = text.replace('pool_free(&g_pool);','free(g_profile_text); g_profile_text = NULL;')
    text = text.replace('if (!buf) { fclose(f); abort(); }','if (!buf) { fclose(f); return NULL; }')
    text = text.replace('    buf[got] = 0;', '    if (got != (size_t)sz || memchr(buf, 0, got)) { free(buf); return NULL; }\n    buf[got] = 0;')
    path.write_text(text)
