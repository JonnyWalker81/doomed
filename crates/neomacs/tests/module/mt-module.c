/* A test module that exercises every emacs_env function of emacs-module.h
   (Emacs 31).  tests/module.rs builds it and runs module-test.el against it
   in neomacs and, when one is installed, GNU Emacs; the outputs must agree.

   Variants for module-load's failures: -DMT_NO_GPL (no
   plugin_is_GPL_compatible), -DMT_NO_INIT (no emacs_module_init),
   -DMT_INIT_FAIL (init returns 7), -DMT_INIT_SIGNAL (init leaves a signal
   pending).  */

#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "emacs-module.h"

#ifndef MT_NO_GPL
int plugin_is_GPL_compatible;
#endif

static int finalized_ptrs;
static int finalized_functions;
static int pending_probe[4];

static void ptr_finalizer (void *p) { finalized_ptrs++; free (p); }
static void other_finalizer (void *p) { (void) p; }
static void function_finalizer (void *p) { finalized_functions++; free (p); }

static emacs_value nil (emacs_env *env) { return env->intern (env, "nil"); }

static emacs_value
list (emacs_env *env, ptrdiff_t n, emacs_value *items)
{
  return env->funcall (env, env->intern (env, "list"), n, items);
}

static emacs_value
integer (emacs_env *env, intmax_t n)
{
  return env->make_integer (env, n);
}

/* (mt-sizes): whether this env and runtime are the sizes the header says.  */
static ptrdiff_t runtime_size;
static emacs_value
mt_sizes (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[3] = {
    env->size == sizeof (struct emacs_env_31) ? env->intern (env, "t") : integer (env, env->size),
    runtime_size == sizeof (struct emacs_runtime) ? env->intern (env, "t") : integer (env, runtime_size),
    integer (env, EMACS_MAJOR_VERSION),
  };
  return list (env, 3, items);
}

/* (mt-funcall F &rest ARGS): (return VALUE), (signal SYMBOL DATA) or (throw
   TAG VALUE), the exit cleared.  */
static emacs_value
mt_funcall (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value result = env->funcall (env, args[0], n - 1, args + 1);
  emacs_value symbol, value;
  enum emacs_funcall_exit exit = env->non_local_exit_get (env, &symbol, &value);
  if (exit != env->non_local_exit_check (env))
    return env->intern (env, "exit-check-disagrees");
  env->non_local_exit_clear (env);
  emacs_value items[3];
  switch (exit)
    {
    case emacs_funcall_exit_return:
      items[0] = env->intern (env, "return");
      items[1] = result;
      return list (env, 2, items);
    case emacs_funcall_exit_signal:
      items[0] = env->intern (env, "signal");
      break;
    case emacs_funcall_exit_throw:
      items[0] = env->intern (env, "throw");
      break;
    }
  items[1] = symbol;
  items[2] = value;
  return list (env, 3, items);
}

/* (mt-funcall-through F &rest ARGS): F's value, its exit left to propagate.  */
static emacs_value
mt_funcall_through (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  return env->funcall (env, args[0], n - 1, args + 1);
}

static emacs_value
mt_signal (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  env->non_local_exit_signal (env, args[0], args[1]);
  /* A second exit while one is pending is ignored.  */
  env->non_local_exit_throw (env, args[1], args[0]);
  return args[0];
}

static emacs_value
mt_throw (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  env->non_local_exit_throw (env, args[0], args[1]);
  return args[0];
}

/* (mt-pending): signal, then call env functions that must do nothing.  */
static emacs_value
mt_pending (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value sym = env->intern (env, "mt-error");
  env->non_local_exit_signal (env, sym, nil (env));
  pending_probe[0] = env->make_integer (env, 5) == NULL;
  pending_probe[1] = env->is_not_nil (env, sym) == false;
  pending_probe[2] = env->intern (env, "foo") == NULL;
  pending_probe[3] = env->non_local_exit_check (env) == emacs_funcall_exit_signal;
  return sym;
}

static emacs_value
mt_pending_probe (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[4];
  for (int i = 0; i < 4; i++)
    items[i] = pending_probe[i] ? env->intern (env, "t") : nil (env);
  return list (env, 4, items);
}

static emacs_value
mt_intern (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  ptrdiff_t size = 0;
  env->copy_string_contents (env, args[0], NULL, &size);
  char *name = malloc (size);
  env->copy_string_contents (env, args[0], name, &size);
  emacs_value symbol = env->intern (env, name);
  free (name);
  return symbol;
}

static emacs_value
mt_type_of (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  return env->type_of (env, args[0]);
}

static emacs_value
mt_truth (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[2] = {
    env->is_not_nil (env, args[0]) ? env->intern (env, "t") : nil (env),
    env->eq (env, args[0], args[1]) ? env->intern (env, "t") : nil (env),
  };
  return list (env, 2, items);
}

static emacs_value
mt_integer (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t i = env->extract_integer (env, args[0]);
  if (env->non_local_exit_check (env) != emacs_funcall_exit_return)
    return nil (env);
  return env->make_integer (env, i);
}

static emacs_value
mt_float (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  double f = env->extract_float (env, args[0]);
  if (env->non_local_exit_check (env) != emacs_funcall_exit_return)
    return nil (env);
  return env->make_float (env, f * 2);
}

/* (mt-string S): (SIZE-ASKED COPY SMALL-BUFFER-OK): the size query, the
   string remade from its bytes, and whether a buffer one byte short failed
   (the exit it left propagates when asked by THROUGH).  */
static emacs_value
mt_string (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  ptrdiff_t size = 0;
  if (!env->copy_string_contents (env, args[0], NULL, &size))
    return nil (env);
  char *buffer = malloc (size);
  ptrdiff_t got = size;
  bool ok = env->copy_string_contents (env, args[0], buffer, &got);
  emacs_value copy = env->make_string (env, buffer, size - 1);
  ptrdiff_t small = size - 1;
  bool short_ok = env->copy_string_contents (env, args[0], buffer, &small);
  free (buffer);
  if (n > 1 && env->is_not_nil (env, args[1]))
    return nil (env);
  emacs_value symbol, value;
  enum emacs_funcall_exit exit = env->non_local_exit_get (env, &symbol, &value);
  env->non_local_exit_clear (env);
  emacs_value err[2] = { symbol, value };
  emacs_value items[6] = {
    integer (env, size), ok ? env->intern (env, "t") : nil (env), copy,
    short_ok ? env->intern (env, "t") : nil (env), integer (env, small),
    exit == emacs_funcall_exit_signal ? list (env, 2, err) : nil (env),
  };
  return list (env, 6, items);
}

static const char mixed[] = "a\xc3\xa9\xff\xe2\x82\xac" "z";

/* (mt-bytes): strings made from bytes: unibyte, ASCII, empty, UTF-8.  */
static emacs_value
mt_bytes (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[4] = {
    env->make_unibyte_string (env, mixed, sizeof mixed - 1),
    env->make_string (env, "plain", 5),
    env->make_string (env, "", 0),
    env->make_string (env, "\xc3\xa9t\xc3\xa9", 5),
  };
  return list (env, 4, items);
}

/* (mt-bad-utf8): make_string of bytes that are not UTF-8.  */
static emacs_value
mt_bad_utf8 (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  return env->make_string (env, mixed, sizeof mixed - 1);
}

static emacs_value
mt_make_ptr (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t *p = malloc (sizeof *p);
  *p = env->extract_integer (env, args[0]);
  return env->make_user_ptr (env, ptr_finalizer, p);
}

/* (mt-ptr P &optional NEW): (VALUE OUR-FINALIZER), NEW stored first.  */
static emacs_value
mt_ptr (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t *p = env->get_user_ptr (env, args[0]);
  if (env->non_local_exit_check (env) != emacs_funcall_exit_return)
    return nil (env);
  if (n > 1)
    {
      intmax_t *q = malloc (sizeof *q);
      *q = env->extract_integer (env, args[1]);
      free (p);
      env->set_user_ptr (env, args[0], q);
      p = env->get_user_ptr (env, args[0]);
    }
  emacs_value items[2] = {
    integer (env, *p),
    env->get_user_finalizer (env, args[0]) == ptr_finalizer ? env->intern (env, "t") : nil (env),
  };
  return list (env, 2, items);
}

static emacs_value
mt_swap_finalizer (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  env->set_user_finalizer (env, args[0], other_finalizer);
  bool other = env->get_user_finalizer (env, args[0]) == other_finalizer;
  env->set_user_finalizer (env, args[0], ptr_finalizer);
  return other ? env->intern (env, "t") : nil (env);
}

static emacs_value
mt_finalized (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[2] = { integer (env, finalized_ptrs), integer (env, finalized_functions) };
  return list (env, 2, items);
}

/* (mt-vec V I X): (SIZE OLD NEW) with V[I] set to X.  */
static emacs_value
mt_vec (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  ptrdiff_t size = env->vec_size (env, args[0]);
  intmax_t i = env->extract_integer (env, args[1]);
  emacs_value old = env->vec_get (env, args[0], i);
  env->vec_set (env, args[0], i, args[2]);
  emacs_value items[3] = { integer (env, size), old, env->vec_get (env, args[0], i) };
  return list (env, 3, items);
}

static emacs_value
mt_quit (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value items[2] = {
    env->should_quit (env) ? env->intern (env, "t") : nil (env),
    integer (env, env->process_input (env)),
  };
  return list (env, 2, items);
}

/* (mt-time TIME): (SEC NSEC REMADE).  */
static emacs_value
mt_time (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  struct timespec t = env->extract_time (env, args[0]);
  if (env->non_local_exit_check (env) != emacs_funcall_exit_return)
    return nil (env);
  emacs_value items[3] = { integer (env, t.tv_sec), integer (env, t.tv_nsec), env->make_time (env, t) };
  return list (env, 3, items);
}

/* (mt-big N): (SIGN COUNT REMADE LIMB0).  */
static emacs_value
mt_big (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  int sign = 99;
  ptrdiff_t count = 0;
  if (!env->extract_big_integer (env, args[0], &sign, &count, NULL))
    return nil (env);
  emacs_limb_t *limbs = calloc (count + 1, sizeof *limbs);
  ptrdiff_t got = count;
  env->extract_big_integer (env, args[0], NULL, &got, limbs);
  emacs_value remade = env->make_big_integer (env, sign, got, limbs);
  ptrdiff_t none = 0;
  bool small_ok = count == 0 || env->extract_big_integer (env, args[0], NULL, &none, limbs);
  emacs_value symbol, value;
  enum emacs_funcall_exit exit = env->non_local_exit_get (env, &symbol, &value);
  env->non_local_exit_clear (env);
  emacs_value err[2] = { symbol, value };
  emacs_value items[6] = {
    integer (env, sign), integer (env, count), remade,
    count ? integer (env, (intmax_t) (limbs[0] & 0xffff)) : nil (env),
    small_ok ? env->intern (env, "t") : integer (env, none),
    exit == emacs_funcall_exit_signal ? list (env, 2, err) : nil (env),
  };
  free (limbs);
  return list (env, 6, items);
}

static emacs_value
adder (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t sum = *(intmax_t *) data;
  for (ptrdiff_t i = 0; i < n; i++)
    sum += env->extract_integer (env, args[i]);
  return env->make_integer (env, sum);
}

/* (mt-adder N MIN MAX &optional DOC): a closure adding N to its args.  */
static emacs_value
mt_adder (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t *base = malloc (sizeof *base);
  *base = env->extract_integer (env, args[0]);
  char doc[256] = "";
  const char *docp = NULL;
  if (n > 3 && env->is_not_nil (env, args[3]))
    {
      ptrdiff_t size = sizeof doc;
      env->copy_string_contents (env, args[3], doc, &size);
      docp = doc;
    }
  emacs_value f = env->make_function (env, env->extract_integer (env, args[1]),
                                      env->extract_integer (env, args[2]),
                                      adder, docp, base);
  if (env->non_local_exit_check (env) != emacs_funcall_exit_return)
    {
      free (base);
      return nil (env);
    }
  env->set_function_finalizer (env, f, function_finalizer);
  if (env->get_function_finalizer (env, f) != function_finalizer)
    return nil (env);
  return f;
}

static emacs_value
mt_interactive (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  env->make_interactive (env, args[0], args[1]);
  return args[0];
}

static emacs_value
mt_function_finalizer (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  return env->get_function_finalizer (env, args[0]) == function_finalizer ? env->intern (env, "t") : nil (env);
}

/* Global references: (mt-globals X) makes two of X, frees one, then
   returns (SAME-HANDLE STILL-X), freeing the other.  */
static emacs_value kept_global;
static emacs_value
mt_globals (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  emacs_value a = env->make_global_ref (env, args[0]);
  emacs_value b = env->make_global_ref (env, args[0]);
  env->free_global_ref (env, a);
  emacs_value items[2] = {
    a == b ? env->intern (env, "t") : nil (env),
    env->eq (env, b, args[0]) ? env->intern (env, "t") : nil (env),
  };
  env->free_global_ref (env, b);
  return list (env, 2, items);
}

/* (mt-keep X) keeps a global of X past the call; (mt-kept) returns it.  */
static emacs_value
mt_keep (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  if (kept_global)
    env->free_global_ref (env, kept_global);
  kept_global = env->make_global_ref (env, args[0]);
  return args[0];
}

static emacs_value
mt_kept (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  return kept_global;
}

/* (mt-many-globals N) holds N distinct globals at once (their table
   grows past its first size), then returns the sum of their values
   read back after a collection, freeing them.  */
static emacs_value
mt_many_globals (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t count = env->extract_integer (env, args[0]);
  emacs_value held[256];
  if (count > 256)
    count = 256;
  for (intmax_t i = 0; i < count; i++)
    held[i] = env->make_global_ref (env, env->funcall (env, env->intern (env, "list"), 1,
                                                       (emacs_value[]) { env->make_integer (env, i) }));
  env->funcall (env, env->intern (env, "garbage-collect"), 0, NULL);
  intmax_t sum = 0;
  for (intmax_t i = 0; i < count; i++)
    {
      sum += env->extract_integer (env, env->funcall (env, env->intern (env, "car"), 1, &held[i]));
      env->free_global_ref (env, held[i]);
    }
  return env->make_integer (env, sum);
}

static emacs_value
mt_channel (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  int fd = env->open_channel (env, args[0]);
  return integer (env, fd);
}

/* (mt-many-locals N): makes N locals, returns the sum of every Nth.  */
static emacs_value
mt_many_locals (emacs_env *env, ptrdiff_t n, emacs_value *args, void *data)
{
  intmax_t count = env->extract_integer (env, args[0]);
  emacs_value *values = malloc (count * sizeof *values);
  for (intmax_t i = 0; i < count; i++)
    values[i] = env->make_string (env, "local", 5);
  env->funcall (env, env->intern (env, "garbage-collect"), 0, NULL);
  intmax_t total = 0;
  for (intmax_t i = 0; i < count; i++)
    {
      ptrdiff_t size = 0;
      env->copy_string_contents (env, values[i], NULL, &size);
      total += size;
    }
  free (values);
  return integer (env, total);
}

static void
defun (emacs_env *env, const char *name, ptrdiff_t min, ptrdiff_t max,
       emacs_value (*f) (emacs_env *, ptrdiff_t, emacs_value *, void *),
       const char *doc)
{
  emacs_value args[2] = { env->intern (env, name), env->make_function (env, min, max, f, doc, NULL) };
  env->funcall (env, env->intern (env, "defalias"), 2, args);
}

#ifndef MT_NO_INIT
int
emacs_module_init (struct emacs_runtime *runtime)
{
  runtime_size = runtime->size;
  if (runtime->size < sizeof *runtime)
    return 1;
  emacs_env *env = runtime->get_environment (runtime);
  if (env->size < sizeof *env)
    return 2;
#ifdef MT_INIT_FAIL
  return 7;
#endif
#ifdef MT_INIT_SIGNAL
  emacs_value data[1] = { env->make_string (env, "from init", 9) };
  env->non_local_exit_signal (env, env->intern (env, "mt-init-error"), list (env, 1, data));
  return 0;
#endif
  defun (env, "mt-sizes", 0, 0, mt_sizes, "Sizes.");
  defun (env, "mt-funcall", 1, emacs_variadic_function, mt_funcall, "Call F.\n\n(fn F &rest ARGS)");
  defun (env, "mt-funcall-through", 1, emacs_variadic_function, mt_funcall_through, NULL);
  defun (env, "mt-signal", 2, 2, mt_signal, NULL);
  defun (env, "mt-throw", 2, 2, mt_throw, NULL);
  defun (env, "mt-pending", 0, 0, mt_pending, NULL);
  defun (env, "mt-pending-probe", 0, 0, mt_pending_probe, NULL);
  defun (env, "mt-intern", 1, 1, mt_intern, NULL);
  defun (env, "mt-type-of", 1, 1, mt_type_of, NULL);
  defun (env, "mt-truth", 2, 2, mt_truth, NULL);
  defun (env, "mt-integer", 1, 1, mt_integer, NULL);
  defun (env, "mt-float", 1, 1, mt_float, NULL);
  defun (env, "mt-string", 1, 2, mt_string, NULL);
  defun (env, "mt-bytes", 0, 0, mt_bytes, NULL);
  defun (env, "mt-bad-utf8", 0, 0, mt_bad_utf8, NULL);
  defun (env, "mt-make-ptr", 1, 1, mt_make_ptr, NULL);
  defun (env, "mt-ptr", 1, 2, mt_ptr, NULL);
  defun (env, "mt-swap-finalizer", 1, 1, mt_swap_finalizer, NULL);
  defun (env, "mt-finalized", 0, 0, mt_finalized, NULL);
  defun (env, "mt-vec", 3, 3, mt_vec, NULL);
  defun (env, "mt-quit", 0, 0, mt_quit, NULL);
  defun (env, "mt-time", 1, 1, mt_time, NULL);
  defun (env, "mt-big", 1, 1, mt_big, NULL);
  defun (env, "mt-adder", 3, 4, mt_adder, NULL);
  defun (env, "mt-interactive", 2, 2, mt_interactive, NULL);
  defun (env, "mt-function-finalizer", 1, 1, mt_function_finalizer, NULL);
  defun (env, "mt-globals", 1, 1, mt_globals, NULL);
  defun (env, "mt-keep", 1, 1, mt_keep, NULL);
  defun (env, "mt-kept", 0, 0, mt_kept, NULL);
  defun (env, "mt-many-globals", 1, 1, mt_many_globals, NULL);
  defun (env, "mt-channel", 1, 1, mt_channel, NULL);
  defun (env, "mt-many-locals", 1, 1, mt_many_locals, NULL);
  emacs_value feature[1] = { env->intern (env, "mt-module") };
  env->funcall (env, env->intern (env, "provide"), 1, feature);
  return 0;
}
#endif
