// The BMC's side of the console's WebSocket, for tests/phone.rs by hand with 3.90's own scripts: it takes the place of
// the browser's WebSocket, greets rfb.js as the BMC does (RFB 055.008, its security type 16), and sends the server's
// screen, a test picture, in the AST2100's own coding, which 3.90's ast2100.js decodes. bmc.screen(width, height) is
// the server at a resolution; bmc.pointers, bmc.keys and bmc.powers keep what the console sent.
var bmc = { pointers: [], keys: [], powers: [], width: 1024, height: 768 };

bmc.reach = function (bytes) {
    bmc.socket.onmessage({ data: new Uint8Array(bytes).buffer });
};

bmc.word = function (number) {
    return [number >>> 24, number >>> 16 & 255, number >>> 8 & 255, number & 255];
};

// The test picture: a white line round its edge, a mark of its own in each corner, its size, and lines of small text.
bmc.picture = function (width, height) {
    var canvas = document.createElement('canvas'), draw;
    canvas.width = width;
    canvas.height = height;
    draw = canvas.getContext('2d');
    draw.fillStyle = '#123a66';
    draw.fillRect(0, 0, width, height);
    draw.strokeStyle = '#ffffff';
    draw.lineWidth = 8;
    draw.strokeRect(4, 4, width - 8, height - 8);
    draw.textBaseline = 'middle';
    draw.textAlign = 'center';
    [['1', 0, 0, '#d02020'], ['2', width - 96, 0, '#208020'], ['3', 0, height - 96, '#c08000'],
     ['4', width - 96, height - 96, '#8020a0']].forEach(function (mark) {
        draw.fillStyle = mark[3];
        draw.fillRect(mark[1], mark[2], 96, 96);
        draw.fillStyle = '#ffffff';
        draw.font = 'bold 72px sans-serif';
        draw.fillText(mark[0], mark[1] + 48, mark[2] + 52);
    });
    draw.font = 'bold 64px sans-serif';
    draw.fillText(width + ' x ' + height, width / 2, height / 2 - 40);
    draw.font = '16px monospace';
    draw.fillText('C:\\Windows\\system32> small text, as a server shows it', width / 2, height / 2 + 24);
    return draw.getImageData(0, 0, width, height).data;
};

// The picture in the AST2100's coding, 4:4:4: each 8 by 8 block of two colours (6), both given anew, and a bit for each
// of its pixels; the end (9); the bits in 32-bit words, the first highest, each word's lowest byte first.
bmc.coded = function (pixels, width, height) {
    var bytes = [4, 4, 444 >> 8, 444 & 255], word = 0, room = 32;
    function put(bits, count) {
        while (count > 0) {
            var take = Math.min(count, room);
            word = (word | (bits >>> (count - take) & (take === 32 ? -1 : (1 << take) - 1)) << (room - take)) >>> 0;
            count -= take;
            room -= take;
            if (room === 0) {
                bytes.push(word & 255, word >>> 8 & 255, word >>> 16 & 255, word >>> 24);
                word = 0;
                room = 32;
            }
        }
    }
    function pixel(x, y) {
        var at = (Math.min(y, height - 1) * width + Math.min(x, width - 1)) * 4;
        return [pixels[at], pixels[at + 1], pixels[at + 2]];
    }
    function far(a, b) {
        return Math.abs(a[0] - b[0]) + Math.abs(a[1] - b[1]) + Math.abs(a[2] - b[2]);
    }
    function yuv(c) {
        var y = 0.257 * c[0] + 0.504 * c[1] + 0.098 * c[2] + 16;
        var cb = -0.148 * c[0] - 0.291 * c[1] + 0.439 * c[2] + 128;
        var cr = 0.439 * c[0] - 0.368 * c[1] - 0.071 * c[2] + 128;
        return Math.round(y) << 16 | Math.round(cb) << 8 | Math.round(cr);
    }
    for (var top = 0; top < height; top += 8) {
        for (var left = 0; left < width; left += 8) {
            var block = [], one, two, i;
            for (i = 0; i < 64; i++) { block.push(pixel(left + i % 8, top + (i >> 3))); }
            one = block[0];
            two = block.reduce(function (best, c) { return far(c, one) > far(best, one) ? c : best; }, one);
            put(6, 4);
            put(4, 3);
            put(yuv(one), 24);
            put(5, 3);
            put(yuv(two), 24);
            for (i = 0; i < 64; i++) { put(far(block[i], two) < far(block[i], one) ? 1 : 0, 1); }
        }
    }
    put(9, 4);
    put(0, 32);
    put(0, 32);
    return bytes;
};

// The server's screen at a resolution, whole.
bmc.screen = function (width, height) {
    var data = bmc.coded(bmc.picture(width, height), width, height);
    bmc.width = width;
    bmc.height = height;
    // Twice: at a change of resolution, 3.90's ast2100.js gives the first frame the last one's size.
    for (var i = 0; i < 2; i++) {
        bmc.reach([0, 0, 0, 1, 0, 0, 0, 0, width >> 8, width & 255, height >> 8, height & 255]
            .concat(bmc.word(87), bmc.word(0), bmc.word(data.length), data));
    }
};

// What the console sent once greeted, message by message, each with its length.
bmc.hears = function (sent) {
    var lengths = { 3: 10, 4: 18, 5: 18, 7: 3, 25: 1, 26: 2, 50: 5, 54: 3, 55: 1, 58: 1, 59: 13 };
    for (var at = 0; at < sent.length; at += lengths[sent[at]]) {
        if (!lengths[sent[at]]) { throw new Error('the console sent a message unknown, ' + sent[at]); }
        if (sent[at] === 4) {
            bmc.keys.push({ down: sent[at + 2] === 1, usage: sent[at + 8] });
        } else if (sent[at] === 5) {
            bmc.pointers.push({ mask: sent[at + 2], x: sent[at + 3] << 8 | sent[at + 4], y: sent[at + 5] << 8 | sent[at + 6] });
        } else if (sent[at] === 26) {
            bmc.powers.push(sent[at + 1]);
        }
    }
};

window.WebSocket = function () {
    var turn = 0, ascii = function (text) { return text.split('').map(function (c) { return c.charCodeAt(0); }); };
    // What the BMC says after each of the console's first four: its version, its security type, its user, its hello.
    var says = [
        function () { return [1, 16]; },
        function () { return new Array(25).join('0').split('').map(Number); },
        function () { return [0, 0, 0, 0]; },
        function () {
            return [bmc.width >> 8, bmc.width & 255, bmc.height >> 8, bmc.height & 255, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255,
                16, 8, 0, 0, 0, 0].concat(bmc.word(4), ascii('test'), bmc.word(0), bmc.word(1), [1, 1, 1, 1]);
        }
    ];
    this.readyState = 1;
    this.bufferedAmount = 0;
    this.protocol = 'binary';
    this.binaryType = 'arraybuffer';
    this.close = function () {};
    this.send = function (data) {
        var sent = new Uint8Array(data);
        if (turn < says.length) {
            setTimeout(function (say) { bmc.reach(say()); }, 0, says[turn++]);
        } else {
            bmc.hears(sent);
        }
    };
    bmc.socket = this;
    setTimeout(function (socket) { socket.onopen(); bmc.reach(ascii('RFB 055.008\n')); }, 0, this);
};
window.WebSocket.CONNECTING = 0;
window.WebSocket.OPEN = 1;
window.WebSocket.prototype.binaryType = 'arraybuffer';
