#include <QtCore/QEvent>
#include <QtGui/QWheelEvent>
#include <QtWidgets/QWidget>

namespace {
using Scroll = bool (*)(void *, float, float, float);
using Release = void (*)(void *);

class ChatWheelFilter final : public QObject {
public:
    ChatWheelFilter(QWidget *widget, void *context, Scroll scroll, Release release)
        : QObject(widget), context(context), scroll(scroll), release(release) {
        widget->installEventFilter(this);
    }

    ~ChatWheelFilter() override { release(context); }

    bool eventFilter(QObject *, QEvent *event) override {
        if (event->type() != QEvent::Wheel)
            return false;
        auto *wheel = static_cast<QWheelEvent *>(event);
        const auto angle = wheel->angleDelta();
        // Wayland can attach a small pixel delta to unphased wheel events.
        // Use the angle to retain fractional detents and leave phased gestures to Slint.
        if (wheel->phase() != Qt::NoScrollPhase || wheel->buttons() != Qt::NoButton
            || wheel->modifiers() != Qt::NoModifier || qAbs(angle.x()) >= qAbs(angle.y()))
            return false;
        const auto position = wheel->position();
        if (!scroll(context, position.x(), position.y(), angle.y() / 120.0f))
            return false;
        wheel->accept();
        return true;
    }

private:
    void *context;
    Scroll scroll;
    Release release;
};
}

extern "C" void akerflux_install_qt_wheel_filter(
    QWidget *widget, void *context, Scroll scroll, Release release) {
    new ChatWheelFilter(widget, context, scroll, release);
}
