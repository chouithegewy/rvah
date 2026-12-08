package com.rvah.tv

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class OnceTest {
    @Test
    fun the_work_is_done_once_and_nobody_goes_on_before_it_is_done() {
        // Two threads need the native library at the same moment. The one
        // that came second must not go on to its own call while the first
        // is still loading: that is the pair that locked each other out.
        val begun = CountDownLatch(1)
        val mayFinish = CountDownLatch(1)
        val runs = AtomicInteger()
        val once = Once {
            runs.incrementAndGet()
            begun.countDown()
            mayFinish.await()
        }
        val first = thread { once.ensure() }
        assertTrue(begun.await(5, TimeUnit.SECONDS))
        val secondWentOn = CountDownLatch(1)
        val second = thread {
            once.ensure()
            secondWentOn.countDown()
        }
        assertFalse("it waits for the one that is loading", secondWentOn.await(300, TimeUnit.MILLISECONDS))
        mayFinish.countDown()
        assertTrue(secondWentOn.await(5, TimeUnit.SECONDS))
        first.join(5000)
        second.join(5000)
        once.ensure()
        assertEquals(1, runs.get())
    }

    @Test
    fun work_that_failed_fails_for_the_one_who_asked_and_is_tried_again() {
        // A library that is not the one the bindings were made from is
        // refused with a sentence; whoever asks next hears it too.
        val runs = AtomicInteger()
        val once = Once {
            if (runs.incrementAndGet() == 1) error("the native library is not the right one")
        }
        try {
            once.ensure()
            fail("the failure reaches the one who asked")
        } catch (e: IllegalStateException) {
            assertEquals("the native library is not the right one", e.message)
        }
        once.ensure()
        once.ensure()
        assertEquals(2, runs.get())
    }
}
