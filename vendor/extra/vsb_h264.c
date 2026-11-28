/* Schmale C-Schicht über libavcodec (H.264-Decoder, vendor/ffmpeg), damit die Rust-Seite die Struktur-Layouts von
 * FFmpeg nicht kennen muss. Gebraucht für H.264, das Windows nicht decodieren kann: High 10, High 4:2:2 (z. B.
 * Panasonic GH5 „10bit 4:2:2“), High 4:4:4. */

#include <string.h>
#include "libavcodec/avcodec.h"
#include "libavutil/frame.h"
#include "libavutil/log.h"
#include "libavutil/mem.h"
#include "libavutil/pixdesc.h"

typedef struct {
    AVCodecContext *ctx;
    AVPacket *pkt;
    AVFrame *frame;
} VsbH264;

/* Ein decodiertes Bild: Ebenen Y, U, V (bei mehr als 8 Bit je Wert 2 Bytes, little endian). */
typedef struct {
    int width, height;
    int bits;          /* 8, 9, 10, 12 */
    int log2_chroma_w; /* 1 = halbe Breite (4:2:0, 4:2:2), 0 = volle (4:4:4) */
    int log2_chroma_h; /* 1 = halbe Höhe (4:2:0), 0 = volle (4:2:2, 4:4:4) */
    int full_range;
    int matrix;   /* ISO/IEC 23001-8: 1 = BT.709, 5/6 = BT.601, 9 = BT.2020 */
    int transfer; /* 16 = PQ, 18 = HLG */
    long long pts;
    const unsigned char *plane[3];
    int stride[3];
} VsbPicture;

/* `avcc`: Inhalt der avcC-Box (Parametersätze, Länge der NAL-Längenfelder). */
void *vsb_h264_open(const unsigned char *avcc, int len, int threads) {
    const AVCodec *codec;
    VsbH264 *h;
    av_log_set_level(AV_LOG_QUIET);
    codec = avcodec_find_decoder(AV_CODEC_ID_H264);
    if (!codec)
        return NULL;
    h = av_mallocz(sizeof(*h));
    if (!h)
        return NULL;
    h->ctx = avcodec_alloc_context3(codec);
    h->pkt = av_packet_alloc();
    h->frame = av_frame_alloc();
    if (!h->ctx || !h->pkt || !h->frame)
        goto fail;
    if (len > 0) {
        h->ctx->extradata = av_mallocz(len + AV_INPUT_BUFFER_PADDING_SIZE);
        if (!h->ctx->extradata)
            goto fail;
        memcpy(h->ctx->extradata, avcc, len);
        h->ctx->extradata_size = len;
    }
    h->ctx->thread_count = threads > 0 ? threads : 0;
    h->ctx->thread_type = FF_THREAD_FRAME | FF_THREAD_SLICE;
    if (avcodec_open2(h->ctx, codec, NULL) < 0)
        goto fail;
    return h;
fail:
    av_frame_free(&h->frame);
    av_packet_free(&h->pkt);
    avcodec_free_context(&h->ctx);
    av_free(h);
    return NULL;
}

/* Ein Sample (NAL-Einheiten mit Längenfeldern wie im MP4) übergeben; `data == NULL` leert den Decoder.
 * 0 = angenommen, 1 = erst Bilder abholen (voll), < 0 = Fehler. */
int vsb_h264_send(void *p, const unsigned char *data, int len, long long pts) {
    VsbH264 *h = p;
    int r;
    if (!data) {
        r = avcodec_send_packet(h->ctx, NULL);
        return r == AVERROR_EOF ? 0 : r;
    }
    r = av_new_packet(h->pkt, len);
    if (r < 0)
        return r;
    memcpy(h->pkt->data, data, len);
    h->pkt->pts = pts;
    h->pkt->dts = AV_NOPTS_VALUE;
    r = avcodec_send_packet(h->ctx, h->pkt);
    av_packet_unref(h->pkt);
    if (r == AVERROR(EAGAIN))
        return 1;
    return r;
}

/* Nächstes Bild abholen: 0 = Bild in `out` (gültig bis zum nächsten Aufruf), 1 = weitere Daten nötig, 2 = Ende,
 * < 0 = Fehler. */
int vsb_h264_receive(void *p, VsbPicture *out) {
    VsbH264 *h = p;
    const AVPixFmtDescriptor *d;
    int i, r;
    av_frame_unref(h->frame);
    r = avcodec_receive_frame(h->ctx, h->frame);
    if (r == AVERROR(EAGAIN))
        return 1;
    if (r == AVERROR_EOF)
        return 2;
    if (r < 0)
        return r;
    d = av_pix_fmt_desc_get(h->frame->format);
    if (!d || d->nb_components < 1)
        return -1;
    out->width = h->frame->width;
    out->height = h->frame->height;
    out->bits = d->comp[0].depth;
    out->log2_chroma_w = d->log2_chroma_w;
    out->log2_chroma_h = d->log2_chroma_h;
    out->full_range = h->frame->color_range == AVCOL_RANGE_JPEG;
    out->matrix = h->frame->colorspace;
    out->transfer = h->frame->color_trc;
    out->pts = h->frame->pts != AV_NOPTS_VALUE ? h->frame->pts : h->frame->best_effort_timestamp;
    for (i = 0; i < 3; i++) {
        out->plane[i] = d->nb_components > i ? h->frame->data[i] : NULL;
        out->stride[i] = h->frame->linesize[i];
    }
    return 0;
}

/* Nach einem Sprung: alle zwischengespeicherten Bilder verwerfen. */
void vsb_h264_flush(void *p) {
    VsbH264 *h = p;
    avcodec_flush_buffers(h->ctx);
}

void vsb_h264_close(void *p) {
    VsbH264 *h = p;
    if (!h)
        return;
    av_frame_free(&h->frame);
    av_packet_free(&h->pkt);
    avcodec_free_context(&h->ctx);
    av_free(h);
}
