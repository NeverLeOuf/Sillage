/* Imite la capture d'écran de KWin 6.8 : image DMA-BUF avec modificateurs, choix final du
 * modificateur par une deuxième négociation, et limite d'images/s égale à celle de l'écran.
 * Sans DMA-BUF, il envoie une vraie image animée en mémoire. Les « DMA-BUF » sont de simples memfd : seul l'échange des formats est testé.
 * Usage : faux_kwin <fréquence de l'écran en Hz> <modificateur>...   (affiche le numéro du nœud) */
#define _GNU_SOURCE
#include <pipewire/pipewire.h>
#include <spa/param/video/format-utils.h>
#include <spa/param/buffers-types.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

enum { W = 1920, H = 1080 };
static struct pw_main_loop *loop;
static struct pw_stream *stream;
static uint64_t mods[16], chosen;
static int n_mods, has_chosen, hz, announced;

static struct spa_pod *format(struct spa_pod_builder *b, const uint64_t *m, int n, uint32_t flags)
{
    struct spa_pod_frame f[2];
    struct spa_rectangle size = SPA_RECTANGLE(W, H);
    struct spa_fraction zero = SPA_FRACTION(0, 1), max = SPA_FRACTION(hz * 1000, 1000);
    spa_pod_builder_push_object(b, &f[0], SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
    spa_pod_builder_add(b, SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
        SPA_FORMAT_VIDEO_size, SPA_POD_CHOICE_RANGE_Rectangle(&size, &size, &size),
        SPA_FORMAT_VIDEO_framerate, SPA_POD_Fraction(&zero),
        SPA_FORMAT_VIDEO_maxFramerate, SPA_POD_CHOICE_RANGE_Fraction(&max, &zero, &max),
        SPA_FORMAT_VIDEO_format, SPA_POD_CHOICE_ENUM_Id(3, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRA, SPA_VIDEO_FORMAT_BGRx), 0);
    if (n) {
        spa_pod_builder_prop(b, SPA_FORMAT_VIDEO_modifier, flags);
        spa_pod_builder_push_choice(b, &f[1], SPA_CHOICE_Enum, 0);
        for (int i = 0; i < n; i++) {
            spa_pod_builder_long(b, m[i]);
            if (!i) spa_pod_builder_long(b, m[i]);
        }
        spa_pod_builder_pop(b, &f[1]);
    }
    return spa_pod_builder_pop(b, &f[0]);
}

static int formats(struct spa_pod_builder *b, const struct spa_pod **p)
{
    int n = 0;
    if (has_chosen) p[n++] = format(b, &chosen, 1, SPA_POD_PROP_FLAG_MANDATORY);
    p[n++] = format(b, mods, n_mods, SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE);
    p[n++] = format(b, NULL, 0, 0);
    return n;
}

static void param_changed(void *d, uint32_t id, const struct spa_pod *p)
{
    uint8_t buf[4096];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof buf);
    const struct spa_pod *params[3];
    if (!p || id != SPA_PARAM_Format) return;
    const struct spa_pod_prop *m = spa_pod_find_prop(p, NULL, SPA_FORMAT_VIDEO_modifier);
    struct spa_video_info_raw info = {0};
    spa_format_video_raw_parse(p, &info);
    fprintf(stderr, "format reçu : %s, limite %u/%u\n", m ? "DMA-BUF" : "mémoire", info.max_framerate.num, info.max_framerate.denom);
    if (m) {
        const uint64_t *v = SPA_POD_CHOICE_VALUES(&m->value);
        if (!has_chosen || chosen != v[0]) {
            chosen = v[0]; has_chosen = 1;
            usleep(50000); /* KWin crée ici une image d’essai sur la carte graphique */
            pw_stream_update_params(stream, params, formats(&b, params));
            return;
        }
    } else has_chosen = 0;
    int type = m ? 1 << SPA_DATA_DmaBuf : 1 << SPA_DATA_MemFd;
    params[0] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_CHOICE_RANGE_Int(3, 2, 4),
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int(type),
        SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
        SPA_PARAM_BUFFERS_size, SPA_POD_Int(W * H * 4), SPA_PARAM_BUFFERS_stride, SPA_POD_Int(W * 4));
    params[1] = spa_pod_builder_add_object(&b, SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
        SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Header), SPA_PARAM_META_size, SPA_POD_Int(sizeof(struct spa_meta_header)));
    pw_stream_update_params(stream, params, 2);
}

static void add_buffer(void *d, struct pw_buffer *b)
{
    struct spa_data *s = &b->buffer->datas[0];
    s->type = s->type & (1 << SPA_DATA_DmaBuf) ? SPA_DATA_DmaBuf : SPA_DATA_MemFd;
    s->fd = memfd_create("image", MFD_CLOEXEC);
    s->flags = SPA_DATA_FLAG_READWRITE;
    s->mapoffset = 0;
    s->maxsize = W * H * 4;
    s->data = NULL;
    if (ftruncate(s->fd, s->maxsize)) perror("ftruncate");
}

static void remove_buffer(void *d, struct pw_buffer *b) { close(b->buffer->datas[0].fd); }

static void state_changed(void *d, enum pw_stream_state o, enum pw_stream_state s, const char *e)
{
    if (e) fprintf(stderr, "erreur : %s\n", e);
    if (s == PW_STREAM_STATE_PAUSED && !announced++) { printf("%u\n", pw_stream_get_node_id(stream)); fflush(stdout); }
}

/* Bandes qui défilent, avec du grain : l'encodeur a du vrai travail. */
static void draw(int fd)
{
    static uint32_t n, line[W];
    uint32_t *p = mmap(NULL, W * H * 4, PROT_WRITE, MAP_SHARED, fd, 0);
    if (p == MAP_FAILED) return;
    n++;
    for (int x = 0; x < W; x++) line[x] = 0xFF000000 | ((x + n * 8) & 255) << 16 | (n * 3 & 255) << 8 | ((x * 2654435761u + n * 97) >> 28) * 6;
    for (int y = 0; y < H; y++) memcpy(p + y * W, line, sizeof line);
    munmap(p, W * H * 4);
}

static void frame(void *d, uint64_t n)
{
    struct pw_buffer *b;
    if (pw_stream_get_state(stream, NULL) != PW_STREAM_STATE_STREAMING || !(b = pw_stream_dequeue_buffer(stream))) return;
    struct spa_data *s = &b->buffer->datas[0];
    if (s->type == SPA_DATA_MemFd) draw(s->fd);
    s->chunk->offset = 0; s->chunk->size = W * H * 4; s->chunk->stride = W * 4;
    struct spa_meta_header *h = spa_buffer_find_meta_data(b->buffer, SPA_META_Header, sizeof *h);
    if (h) {
        struct timespec t;
        clock_gettime(CLOCK_MONOTONIC, &t);
        h->flags = 0; h->dts_offset = 0; h->pts = SPA_TIMESPEC_TO_NSEC(&t);
    }
    pw_stream_queue_buffer(stream, b);
    pw_stream_trigger_process(stream);
}

static const struct pw_stream_events events = { PW_VERSION_STREAM_EVENTS,
    .param_changed = param_changed, .add_buffer = add_buffer, .remove_buffer = remove_buffer, .state_changed = state_changed };

int main(int argc, char **argv)
{
    uint8_t buf[4096];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof buf);
    const struct spa_pod *params[3];
    hz = atoi(argv[1]);
    for (int i = 2; i < argc && n_mods < 16; i++) mods[n_mods++] = strtoull(argv[i], NULL, 0);
    pw_init(&argc, &argv);
    loop = pw_main_loop_new(NULL);
    stream = pw_stream_new_simple(pw_main_loop_get_loop(loop), "faux-kwin",
        pw_properties_new(PW_KEY_MEDIA_CLASS, "Video/Source", PW_KEY_NODE_NAME, "faux-kwin", NULL), &events, NULL);
    pw_stream_connect(stream, PW_DIRECTION_OUTPUT, PW_ID_ANY,
        PW_STREAM_FLAG_DRIVER | PW_STREAM_FLAG_ALLOC_BUFFERS, params, formats(&b, params));
    struct timespec t = { 0, 1000000000 / hz };
    struct spa_source *timer = pw_loop_add_timer(pw_main_loop_get_loop(loop), frame, NULL);
    pw_loop_update_timer(pw_main_loop_get_loop(loop), timer, &t, &t, false);
    pw_main_loop_run(loop);
}
