// Stands in for the scripts of 3.90's that the iKVM page loads and the patch leaves alone, none of them in this
// repository, for tests/phone.rs: enough of noVNC's Util for the patch's display.js and input.js; a console made of the
// two on the page's canvas; and what Bootstrap, the virtual keyboard and nav_ui.js do to the page that the patch has to do
// with. console_.display.resize(width, height) is the server at a resolution; console_.sent keeps what its mouse sends,
// console_.opened the dialogs opened, and console_.errors what went wrong.
var console_ = { sent: [], opened: [], errors: [] };

window.addEventListener('error', function (e) {
    console_.errors.push(e.message + ' (' + e.filename + ':' + e.lineno + ')');
});

var Util = {
    Engine: {},
    Debug: function () {},
    Info: function () {},
    Warn: function () {},
    browserSupportsCursorURIs: function () { return false; },
    addEvent: function (target, type, handler) { target.addEventListener(type, handler, false); },
    stopEvent: function (e) { e.stopPropagation(); e.preventDefault(); },
    set_defaults: function (object, given, defaults) {
        [defaults, given].forEach(function (values) {
            Object.keys(values).forEach(function (name) { object['_' + name] = values[name]; });
        });
    },
    make_properties: function (type, properties) {
        properties.forEach(function (property) {
            var name = property[0], own = type.prototype;
            own['get_' + name] = own['get_' + name] || function () { return this['_' + name]; };
            own['set_' + name] = own['set_' + name] || function (value) { this['_' + name] = value; };
        });
    },
    // As noVNC's: where the event is on the element, by the scale the mouse was told.
    getEventPosition: function (e, element, scale) {
        var box = element.getBoundingClientRect(), at = e.changedTouches ? e.changedTouches[0] : e;
        var x = at.clientX - box.left, y = at.clientY - box.top;
        return {
            x: Math.max(Math.min(x, element.width - 1), 0) / scale, y: Math.max(Math.min(y, element.height - 1), 0) / scale,
            realx: x / scale, realy: y / scale
        };
    },
    load_scripts: function () {
        var left = ['input.js', 'display.js'];
        (function next() {
            var script = document.createElement('script');
            if (left.length === 0) { return console_.start(document.getElementById('noVNC_canvas')); }
            script.src = '/novnc/include/' + left.shift();
            script.onload = next;
            document.head.appendChild(script);
        })();
    }
};

console_.start = function (canvas) {
    console_.display = new Display({ target: canvas });
    console_.mouse = new Mouse({
        target: canvas,
        onMouseButton: function (x, y, down) { console_.sent.push([down ? 'down' : 'up', x, y]); },
        onMouseWheel: function (x, y) { console_.sent.push(['wheel', x, y]); },
        onMouseMove: function (x, y) { console_.sent.push(['move', x, y]); }
    });
    console_.mouse.grab();
    console_.keyboard(canvas);
    // As nav_ui.js does, at each load in any browser but Chrome.
    if (navigator.userAgent.indexOf('Chrome') < 0) { console_.open('VideoRecordingModal'); }
    console_.ready = true;
};

// A dialog opened by its id, as jQuery and Bootstrap open one: nothing, where the page has none by that id.
console_.open = function (id) {
    var dialog = document.getElementById(id);
    if (dialog) {
        dialog.style.display = 'block';
        console_.opened.push(id);
    }
};

// The virtual keyboard, as virtualkeyboard.js has it: a button after the canvas, and while it is open, a table of tables
// of keys, last in the body, put by the canvas's foot, which its X closes.
console_.keyboard = function (canvas) {
    var button = document.createElement('img'), table = document.createElement('table');
    var keys = function (rows) {
        return '<td><table><tbody>' + rows.split(' ').map(function (row) {
            return '<tr>' + row.split('').map(function (key) { return '<td>' + key + '</td>'; }).join('') + '</tr>';
        }).join('') + '</tbody></table></td>';
    };
    button.className = 'keyboardInputInitiator';
    button.onclick = function () { document.body.appendChild(table); };
    canvas.parentNode.insertBefore(button, canvas.nextSibling);
    table.id = 'keyboardInputMaster';
    table.style.top = '900px';
    table.style.left = '100px';
    table.innerHTML = '<thead><tr><th colspan="3"><small>-</small><big>+</big><strong>X</strong></th></tr></thead><tbody><tr>' +
        keys('1234567890 qwertyuiop asdfghjkl zxcvbnm') + keys('ud lr') + keys('789 456 123') + '</tr></tbody>';
    table.querySelector('strong').onclick = function () { table.remove(); };
};

// The BMC adds a call of this to each page it serves; 3.90's utils.js has it.
function SmcCsrfInsert() {}

// Bootstrap's menu, which its button folds and unfolds, and the menus in it; and the one thing the patch asks of it.
document.addEventListener('click', function (e) {
    if (e.target.closest('.navbar-toggle')) { document.getElementById('navbar').classList.toggle('in'); }
    if (e.target.closest('[data-toggle=dropdown]')) { e.target.parentNode.classList.toggle('open'); }
});
var $jq = function (selector) {
    return { collapse: function () { document.querySelector(selector).classList.remove('in'); } };
};
